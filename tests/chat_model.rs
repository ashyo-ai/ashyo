use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ashyo::chat::{
    Branched, Bundle, Chat, Error, HumanMessage, Message, Meta, ModelMessage, Role, Spot, State, Store, TreeViewKind,
    Turn, Unsaved,
};
use ashyo::config::Config;
use serde_json::json;

use crate::bundle;
use crate::json;
use crate::scratch;

use bundle::{generated, human, message, model, name, shared, ts, turn, user, uuid as id};
use json::map;
use uuid::Uuid;

fn alternates(ids: &[&str], active: usize) -> Turn {
    turn("t", ids.iter().map(|id| user(id)).collect(), active as u16)
}

fn alternate_ids(turn: &Turn) -> Vec<String> {
    turn.alternates.iter().map(|message| name(message.id())).collect()
}

fn chain(mut turns: Vec<Turn>) -> Vec<Turn> {
    for index in 1..turns.len() {
        turns[index].parent = Some(turns[index - 1].id);
    }
    turns
}

fn chat(turns: Vec<Turn>) -> Chat {
    let mut chat = Chat::new(None);
    chat.state.leaf = turns.last().map(|turn| turn.id);
    chat.turns = Arc::new(shared(chain(turns)));
    chat
}

fn chat_of(ids: &[&str]) -> Chat {
    chat(ids.iter().map(|id| turn(id, vec![user(&format!("{id}-m"))], 0)).collect())
}

fn turn_ids(chat: &Chat) -> Vec<String> {
    chat.turns.iter().map(|t| name(t.id)).collect()
}

#[test]
fn deleting_an_alternate_keeps_the_active_one_or_its_neighbor() {
    type Case<'a> = (&'a [&'a str], usize, usize, &'a [&'a str], Option<u16>);
    let cases: [Case; 5] = [
        (&["a", "b", "c"], 1, 0, &["b", "c"], Some(0)),
        (&["a", "b", "c"], 1, 1, &["a", "c"], Some(1)),
        (&["a", "b", "c"], 2, 2, &["a", "b"], Some(1)),
        (&["a", "b", "c"], 1, 2, &["a", "b"], Some(1)),
        (&["a"], 0, 0, &[], None),
    ];
    for (ids, active, index, ids_after, active_after) in cases {
        let mut turn = alternates(ids, active);
        assert_eq!(name(turn.delete_item(index).id()), ids[index]);
        assert_eq!(alternate_ids(&turn), ids_after, "{ids:?} with {active} active, deleting {index}");
        assert_eq!(turn.active_message, active_after, "{ids:?} with {active} active, deleting {index}");
        assert!(turn.time_modified.is_some());
    }
}

#[test]
fn chat_append_adds_the_last_turn() {
    let mut chat = chat_of(&["a"]);
    chat.append_item(turn("x", vec![user("xm")], 0));
    assert_eq!(turn_ids(&chat), ["a", "x"]);
    assert_eq!(chat.tail_turn().unwrap().id, id("x"));
    assert_eq!(chat.item_count(), 2);
    assert!(chat.time_modified.is_some());
}

#[test]
fn finding_an_unknown_turn_or_message_fails() {
    let chat = chat_of(&["a"]);
    assert_eq!(chat.find_turn(id("a")).unwrap().id, id("a"));
    assert_eq!(chat.find_message(id("a-m")).unwrap().id(), id("a-m"));
    let error = chat.find_turn(id("zz")).unwrap_err();
    assert!(matches!(error, Error::TurnNotFound));
    assert_eq!(error.to_string(), "Turn not found.");
    let error = chat.find_message(id("zz")).unwrap_err();
    assert!(matches!(error, Error::MessageNotFound));
    assert_eq!(error.to_string(), "Message not found.");
}

#[test]
fn register_turn_appends_it() {
    let mut chat = chat_of(&["a"]);
    chat.register_turn(turn("x", vec![message("u", Role::User, "Old")], 0));
    let turn = chat.tail_turn().unwrap();
    assert_eq!(turn.id, id("x"));
    assert_eq!(turn.alternates[0].participant(), "Old");
    assert!(chat.time_modified.is_some());
}

#[test]
fn constructors_stamp_the_selected_persona_and_character_or_the_fixed_system_name() {
    let mut chat = Chat::new(None);
    chat.state.participants.persona.preset = "Ada".to_owned();
    chat.state.participants.character.preset = "Aria".to_owned();

    let human = HumanMessage::new(&chat, &Config::default(), "Hello.".to_owned());
    assert!(uuid_shape(human.id), "{} is not a v4 uuid", human.id);
    assert_ne!(human.id, HumanMessage::new(&chat, &Config::default(), String::new()).id);
    assert_eq!(human.role, Role::User);
    assert_eq!(&*human.participant, "Ada");
    assert_eq!(*human.content, "Hello.");
    assert_eq!(human.time_modified, None);
    assert_eq!(human.content_tokens, None);
    assert_eq!(human.content_hash, None);

    let model = ModelMessage::new(&chat, &Config::default());
    assert!(uuid_shape(model.id), "{} is not a v4 uuid", model.id);
    assert_eq!(model.role, Role::Assistant);
    assert_eq!(&*model.participant, "Aria");
    assert_eq!(*model.content, "");
    assert_eq!(model.time_modified, None);
    assert_eq!(model.provider, None);
    assert_eq!(model.model, None);
    assert_eq!(model.reasoning.as_str(), "");
    assert_eq!(model.completion_tokens, 0);
    assert_eq!(model.reasoning_tokens, 0);
    assert_eq!(model.reasoning_hash, None);
    assert_eq!(model.duration(), 0.0);
    assert_eq!(model.timing.reply_received_time, None);
    assert_eq!(model.finish_reason, None);

    let system = HumanMessage::system("The storm passes.".to_owned());
    assert!(uuid_shape(system.id), "{} is not a v4 uuid", system.id);
    assert_eq!((system.role, &*system.participant), (Role::System, "System"));
    assert_eq!(*system.content, "The storm passes.");
    assert_eq!(&*ModelMessage::with_role(&chat, &Config::default(), Role::System).participant, "System");
}

#[test]
fn a_human_message_can_speak_as_another_participant() {
    let mut chat = Chat::new(None);
    chat.state.participants.persona.preset = "Ada".to_owned();
    let greeting = HumanMessage::with_participant(Role::Assistant, "Nyx".to_owned(), "Hi.".to_owned());
    assert!(uuid_shape(greeting.id), "{} is not a v4 uuid", greeting.id);
    assert_eq!(greeting.role, Role::Assistant);
    assert_eq!(&*greeting.participant, "Nyx");
    assert_eq!(*greeting.content, "Hi.");
    assert_eq!(greeting.time_modified, None);
    assert_eq!(&*HumanMessage::new(&chat, &Config::default(), String::new()).participant, "Ada");
}

#[test]
fn a_new_turn_holds_its_message_active() {
    let chat = Chat::new(None);
    let message = Message::Human(HumanMessage::new(&chat, &Config::default(), "Hello.".to_owned()));
    let turn = Turn::new(message.clone());
    assert!(uuid_shape(turn.id), "{} is not a v4 uuid", turn.id);
    assert_ne!(turn.id, Turn::new(message.clone()).id);
    assert!(turn.enabled);
    assert_eq!(turn.alternates, [message]);
    assert_eq!(turn.active_message, Some(0));
    assert!(turn.time_modified.is_some());
}

#[test]
fn toggling_marks_the_turn_and_chat() {
    let mut chat = chat_of(&["a"]);
    chat.toggle_turn(id("a")).unwrap();
    assert!(!chat.turns[0].enabled);
    assert!(chat.turns[0].time_modified.is_some());
    assert!(chat.time_modified.is_some());
    chat.toggle_turn(id("a")).unwrap();
    assert!(chat.turns[0].enabled);
}

#[test]
fn cycling_wraps_around() {
    let mut chat = chat(vec![alternates(&["a", "b", "c"], 0)]);
    chat.cycle_turn_left(id("t")).unwrap();
    assert_eq!(chat.turns[0].active_message, Some(2));
    assert!(chat.turns[0].time_modified.is_some());
    assert!(chat.time_modified.is_some());
    chat.cycle_turn_right(id("t")).unwrap();
    assert_eq!(chat.turns[0].active_message, Some(0));
    chat.cycle_turn_right(id("t")).unwrap();
    chat.cycle_turn_right(id("t")).unwrap();
    assert_eq!(chat.turns[0].active_message, Some(2));
    chat.cycle_turn_right(id("t")).unwrap();
    assert_eq!(chat.turns[0].active_message, Some(0));
}

#[test]
fn cycling_a_turn_without_alternates_changes_nothing() {
    let mut chat = chat(vec![turn("t", Vec::new(), 0)]);
    chat.cycle_turn_left(id("t")).unwrap();
    chat.cycle_turn_right(id("t")).unwrap();
    assert_eq!(chat.turns[0].active_message, None);
    assert_eq!(chat.time_modified, None);
}

#[test]
fn append_message_activates_it() {
    let mut chat = chat_of(&["a"]);
    let message = ModelMessage::new(&chat, &Config::default());
    let made = message.id;
    chat.append_message(id("a"), Message::Model(Box::new(message))).unwrap();
    let turn = &chat.turns[0];
    assert_eq!(turn.alternates.iter().map(Message::id).collect::<Vec<_>>(), [id("a-m"), made]);
    assert_eq!(turn.active_message, Some(1));
    assert_eq!(turn.alternates[1].participant(), "Assistant");
    assert!(turn.time_modified.is_some());
    assert!(chat.time_modified.is_some());
}

#[test]
fn editing_marks_the_message_turn_and_chat() {
    let mut chat = chat(vec![turn("t", vec![user("u"), generated("g", 0.0, 0.0)], 0)]);
    chat.change_message(id("t"), id("u"), |message| message.edit("  as given\n".to_owned())).unwrap();
    let Message::Human(message) = &chat.turns[0].alternates[0] else {
        panic!("a human message");
    };
    assert_eq!(*message.content, "  as given\n");
    assert!(message.time_modified.is_some());
    assert!(chat.turns[0].time_modified.is_some());
    assert!(chat.time_modified.is_some());

    let mut chat = self::chat(vec![turn("t", vec![generated("g", 0.0, 0.0)], 0)]);
    chat.change_message(id("t"), id("g"), |message| message.edit("new".to_owned())).unwrap();
    assert_eq!(chat.turns[0].alternates[0].content(), "new");
}

#[test]
fn editing_reasoning_marks_the_model_message_turn_and_chat() {
    let mut model = model("g", 0.0, 0.0);
    model.edit_reasoning("alone".to_owned());
    assert_eq!(model.reasoning.as_str(), "alone");
    assert!(model.time_modified.is_some());

    let mut chat = chat(vec![turn("t", vec![generated("g", 0.0, 0.0)], 0)]);
    chat.change_message(id("t"), id("g"), |message| {
        if let Message::Model(model) = message {
            model.edit_reasoning("because".to_owned());
        }
    })
    .unwrap();
    let Message::Model(model) = &chat.turns[0].alternates[0] else {
        panic!("a model message");
    };
    assert_eq!(model.reasoning.as_str(), "because");
    assert!(model.time_modified.is_some());
    assert!(chat.turns[0].time_modified.is_some());
    assert!(chat.time_modified.is_some());
    assert!(matches!(chat.change_message(id("t"), id("zz"), |_| ()), Err(Error::MessageNotFound)));
    assert!(matches!(chat.change_message(id("zz"), id("g"), |_| ()), Err(Error::TurnNotFound)));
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
    assert_eq!(Chat::new(None).meta().last_message_excerpt, "");
    assert_eq!(chat(vec![turn("t", Vec::new(), 0)]).meta().last_message_excerpt, "");
    let first = Message::Human(HumanMessage { content: Arc::new("first".into()), ..human("a", Role::User, "User") });
    let active = Message::Human(HumanMessage {
        content: Arc::new("  Hello,\n\n  there. ".into()),
        ..human("b", Role::User, "User")
    });
    let chat = chat(vec![turn("s", vec![first.clone()], 0), turn("t", vec![first, active], 1)]);
    assert_eq!(chat.meta().last_message_excerpt, "Hello, there.");
}

#[test]
fn only_a_model_message_has_a_duration() {
    assert_eq!(user("a").duration(), 0.0);
    assert_eq!(model("g", 1.5, 0.25).duration(), 1.75);
    assert_eq!(generated("g", 1.5, 0.25).duration(), 1.75);
}

#[test]
fn chat_duration_rounds_the_active_messages_sum() {
    assert_eq!(Chat::new(None).meta().duration, 0);
    let chat_with = |durations: &[f64]| {
        chat(
            durations
                .iter()
                .enumerate()
                .map(|(i, &d)| {
                    turn(&i.to_string(), vec![generated(&format!("m{i}"), d, 0.0), generated("x", 99.0, 0.0)], 0)
                })
                .chain([turn("u", vec![user("u")], 0)])
                .collect(),
        )
    };
    assert_eq!(chat_with(&[1.25, 1.25]).meta().duration, 2);
    assert_eq!(chat_with(&[1.75, 1.75]).meta().duration, 4);
    assert_eq!(chat_with(&[1.2, 0.2]).meta().duration, 1);
}

fn path_ids(chat: &Chat) -> Vec<String> {
    chat.path().into_iter().map(|turn| name(turn.id)).collect()
}

fn parent(chat: &Chat, child: &str) -> Option<String> {
    chat.find_turn(id(child)).unwrap().parent.map(name)
}

fn child(name: &str, parent: Option<&str>) -> Turn {
    Turn { parent: parent.map(id), ..turn(name, vec![user(&format!("{name}-m"))], 0) }
}

fn forked(leaf: &str) -> Chat {
    let tree = [("a", None), ("b", Some("a")), ("c", Some("b")), ("x", Some("b")), ("y", Some("x"))];
    let mut chat = Chat::new(None);
    chat.turns = Arc::new(shared((tree.iter()).map(|&(id, parent)| child(id, parent)).collect()));
    chat.state.leaf = Some(id(leaf));
    chat
}

#[test]
fn a_turns_position_takes_one_pass_over_a_long_chat() {
    let ids: Vec<String> = (0..50_000).map(|n| n.to_string()).collect();
    let chat = chat_of(&ids.iter().map(String::as_str).collect::<Vec<_>>());
    let started = Instant::now();
    assert_eq!(chat.turn_position(id("49999")).unwrap(), 49_999);
    assert!(started.elapsed() < Duration::from_secs(1), "took {:?}", started.elapsed());
}

#[test]
fn the_path_is_the_leaf_and_its_ancestors_root_first() {
    let chat = forked("y");
    assert_eq!(path_ids(&chat), ["a", "b", "x", "y"]);
    assert_eq!(chat.item_count(), 4);
    assert_eq!(chat.tail_turn().unwrap().id, id("y"));
    let chat = forked("c");
    assert_eq!(path_ids(&chat), ["a", "b", "c"]);
    assert_eq!(chat.turn_position(id("y")).unwrap(), 3, "a turn off the path");
    assert_eq!(chat.turn_position(id("c")).unwrap(), 2);
    let mut chat = forked("c");
    chat.state.leaf = None;
    assert!(chat.path().is_empty());
    assert_eq!(chat.item_count(), 0);
    assert!(chat.tail_turn().is_none());
    assert_eq!(chat.meta().last_message_excerpt, "");
    assert_eq!(chat.turns.len(), 5, "every branch is kept");
}

#[test]
fn registering_appends_the_turn_to_the_path_as_its_leaf() {
    let mut chat = Chat::new(None);
    assert_eq!(chat.leaf(), None);
    chat.register_turn(child("a", Some("stale")));
    assert_eq!(parent(&chat, "a"), None);
    assert_eq!(chat.leaf(), Some(id("a")));
    chat.register_turn(child("b", None));
    assert_eq!(parent(&chat, "b").as_deref(), Some("a"));
    assert_eq!(chat.leaf(), Some(id("b")));
    assert_eq!(path_ids(&chat), ["a", "b"]);
}

#[test]
fn switching_moves_only_the_leaf_so_new_turns_branch_off() {
    let mut chat = chat_of(&["a", "b", "c"]);
    chat.switch_leaf(Some(id("a"))).unwrap();
    assert_eq!(path_ids(&chat), ["a"]);
    assert_eq!(chat.time_modified, None, "nothing but the leaf changes");
    chat.register_turn(child("x", None));
    assert_eq!(parent(&chat, "x").as_deref(), Some("a"));
    assert_eq!(path_ids(&chat), ["a", "x"]);
    assert_eq!(turn_ids(&chat), ["a", "b", "c", "x"], "the old branch is kept");
    assert_eq!(parent(&chat, "b").as_deref(), Some("a"));
    chat.switch_leaf(Some(id("c"))).unwrap();
    assert_eq!(path_ids(&chat), ["a", "b", "c"]);
    chat.switch_leaf(Some(id("b"))).unwrap();
    assert_eq!(path_ids(&chat), ["a", "b"], "an inner turn");

    chat.switch_leaf(None).unwrap();
    assert!(chat.path().is_empty(), "the chat itself");
    chat.register_turn(child("r", None));
    assert_eq!(parent(&chat, "r"), None);
    assert_eq!(path_ids(&chat), ["r"]);

    let error = chat.switch_leaf(Some(id("zz"))).unwrap_err();
    assert!(matches!(error, Error::TurnNotFound));
    assert_eq!(chat.leaf(), Some(id("r")), "an unknown turn changes nothing");
}

#[test]
fn a_reply_hangs_from_the_turn_it_was_generated_after() {
    let mut chat = chat_of(&["a", "b"]);
    chat.register_reply(child("r", Some("b")));
    assert_eq!(path_ids(&chat), ["a", "b", "r"], "the leaf still its parent");
    chat.switch_leaf(Some(id("a"))).unwrap();
    chat.register_reply(child("s", Some("r")));
    assert_eq!(parent(&chat, "s").as_deref(), Some("r"));
    assert_eq!(path_ids(&chat), ["a"], "the leaf moved away while it streamed");
    chat.switch_leaf(Some(id("s"))).unwrap();
    chat.register_reply(child("t", Some("gone")));
    assert_eq!(parent(&chat, "t").as_deref(), Some("s"), "its parent gone, it hangs from the leaf");
    assert_eq!(path_ids(&chat), ["a", "b", "r", "s", "t"]);
}

fn branch(chat: &Chat, name: &str) -> Vec<String> {
    let mut names = vec![name.to_owned()];
    let mut step = parent(chat, name);
    while let Some(name) = step {
        step = parent(chat, &name);
        names.insert(0, name);
    }
    names
}

fn said(chat: &Chat) -> Vec<&str> {
    chat.path().into_iter().map(|turn| turn.active().unwrap().content().split_whitespace().next().unwrap()).collect()
}

#[test]
fn a_change_named_by_a_turn_or_message_a_copy_replaced_lands_on_the_active_branch_s_copy() {
    let mut chat = forked("y");
    chat.append_message(id("y"), user("y-n")).unwrap();
    chat.delete_turns(&[id("a")]).unwrap();
    let shared = chat.find_turn(id("y")).unwrap().clone();
    chat.cycle_turn_left(id("y")).unwrap();
    let copy = chat.path().last().unwrap().id;
    chat.change_message(copy, id("y-n"), |message| *message = user("y-edited")).unwrap();
    chat.append_message(id("y"), user("y-o")).unwrap();
    assert_eq!(chat.find_turn(id("y")).unwrap(), &shared, "the branch it was shared with as it was");
    let own = chat.path().last().unwrap().alternates.iter().map(|message| message.id()).collect::<Vec<_>>();
    assert_eq!((own.len(), own[1], own[2]), (3, id("y-edited"), id("y-o")), "both changes on the copy");
    let mut cycled = forked("y");
    cycled.delete_turns(&[id("a")]).unwrap();
    cycled.append_message(id("y"), user("y-n")).unwrap();
    cycled.cycle_turn_left(id("y")).unwrap();
    assert_eq!(
        cycled.path().last().unwrap().active_message,
        Some(0),
        "a cycle named by the shared turn cycles its copy"
    );
}

#[test]
fn a_delete_leaves_the_path_as_a_branch_and_shares_the_rest_through_a_link() {
    let mut chat = forked("y");
    chat.label_turn(&Spot::owned(id("x")), "kept").unwrap();
    let branched = chat.delete_turns(&[id("b"), id("zz"), id("c")]).unwrap();
    assert_eq!(said(&chat), ["a-m", "x-m", "y-m"]);
    let copies = vec![(id("x"), id("x")), (id("y"), id("y"))];
    assert_eq!(branched, Branched { from: 1, copies }, "the rest shared, not copied");
    assert_eq!(path_ids(&chat), ["a", "x", "y"]);
    let link = chat.find_turn(chat.leaf().unwrap()).unwrap();
    let stretch = link.shares.as_ref().expect("the branch ends on its link");
    assert_eq!((stretch.first, stretch.last, link.parent), (id("x"), id("y"), Some(id("a"))));
    assert!(link.alternates.is_empty() && link.active_message.is_none());
    assert_eq!(chat.turns.len(), 6, "one link row, whatever the length of the rest");
    assert_eq!(branch(&chat, "y"), ["a", "b", "x", "y"], "the path it left");
    assert_eq!(branch(&chat, "c"), ["a", "b", "c"]);
    assert_eq!((chat.turn_position(id("y")).unwrap(), chat.item_count()), (2, 3), "numbered along the branch");
    assert!(chat.time_modified.is_some());

    let before = chat.turns.len();
    chat.delete_turns(&[id("a"), id("x")]).unwrap();
    assert_eq!((said(&chat), chat.turns.len()), (vec!["y-m"], before + 1), "one link for both, through the first");
    let link = chat.find_turn(chat.leaf().unwrap()).unwrap();
    assert_eq!(link.parent, None);
    assert!(matches!(chat.delete_turns(&[id("zz"), id("c")]), Err(Error::TurnNotFound)), "none on the path");
}

#[test]
fn a_delete_with_gaps_costs_a_link_for_each_run_between_them_and_a_split_wherever_one_ends() {
    let mut chat = chat_of(&["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11"]);
    chat.delete_turns(&[id("3")]).unwrap();
    let rows = chat.turns.len();
    chat.delete_turns(&[id("7"), id("9")]).unwrap();
    assert_eq!(chat.turns.len(), rows + 4, "a link for each run, and the shared link cut once before each gap");
}

#[test]
fn a_change_copies_its_turn_into_only_the_links_that_borrow_it() {
    let config = Config::default();
    let swiped = turn("m3", vec![user("m3-m"), user("m3-x")], 0);
    let rest = ["m4", "m5", "m6"].map(|id| child(id, None));
    let mut chat = chat([vec![child("m1", None), child("m2", None), swiped], rest.to_vec()].concat());
    chat.delete_turns(&[id("m1")]).unwrap();
    let a = Spot { turn: id("m4"), via: chat.leaf() };
    chat.switch_leaf(Some(id("m6"))).unwrap();
    chat.delete_message(id("m3"), id("m3-x")).unwrap();
    let rows = chat.turns.len();
    let (turn, own) = (chat.path()[2].id, chat.path()[2].alternates[0].id());
    chat.edit_message(&config, turn, own, "b3").unwrap();
    assert_eq!(
        (said(&chat), chat.turns.len()),
        (vec!["m1-m", "m2-m", "b3", "m4-m", "m5-m", "m6-m"], rows),
        "nothing borrows it"
    );
    chat.edit_message(&config, id("m2"), id("m2-m"), "b2").unwrap();
    assert_eq!(chat.turns.len(), rows + 1, "the one link borrowing it gets a copy as it was");
    chat.edit_message(&config, id("m5"), id("m5-m"), "b5").unwrap();
    assert_eq!(said(&chat), ["m1-m", "b2", "b3", "m4-m", "b5", "m6-m"]);
    assert_eq!(chat.turns.len(), rows + 3, "a copy carrying the change and a link split around it");
    chat.switch_leaf(Some(id("m6"))).unwrap();
    assert_eq!(
        said(&chat),
        ["m1-m", "b2", "m3-m", "m4-m", "m5-m", "m6-m"],
        "the turn it owned through parents changed in place"
    );
    assert_eq!(chat.path()[2].item_count(), 2);
    let rows = chat.turns.len();
    chat.switch_to(Some(&a)).unwrap();
    let found = (said(&chat), chat.turns.len());
    assert_eq!(found, (vec!["m2-m", "m3-m", "m4-m"], rows + 1), "a switch inside a link splits it with one row");
    assert_ne!(chat.path()[0].id, id("m2"), "its own copy of the turn as it was");
}

#[test]
fn deleting_the_path_s_end_copies_nothing_and_moves_the_leaf_up() {
    let mut chat = chat_of(&["a", "b", "c"]);
    assert_eq!(chat.delete_turns(&[id("c"), id("b")]).unwrap(), Branched { from: 1, copies: Vec::new() });
    assert_eq!(path_ids(&chat), ["a"]);
    assert_eq!(turn_ids(&chat), ["a", "b", "c"]);
    chat.delete_turns(&[id("a")]).unwrap();
    assert!(chat.path().is_empty() && chat.turns.len() == 3);
}

#[test]
fn a_swipe_s_deletion_copies_its_turn_without_it() {
    let mut chat = chat(vec![alternates(&["a", "b"], 1), turn("u", vec![user("c")], 0)]);
    chat.delete_message(id("t"), id("b")).unwrap();
    assert_eq!(said(&chat), ["a", "c"]);
    let copy = chat.path()[0].clone();
    assert_eq!((copy.item_count(), copy.active_message), (1, Some(0)));
    assert_eq!(alternate_ids(chat.find_turn(id("t")).unwrap()), ["a", "b"], "the original keeps every swipe");
    chat.delete_message(copy.id, copy.alternates[0].id()).unwrap();
    assert_eq!(said(&chat), ["c"], "its only swipe deletes the turn");
    assert!(matches!(chat.delete_message(id("u"), id("zz")), Err(Error::MessageNotFound)));
    assert!(matches!(chat.delete_message(id("t"), id("b")), Err(Error::TurnNotFound)), "a swipe off the path");
}

#[test]
fn a_move_makes_one_branch_marking_what_changed_place_as_moved() {
    let mut chat = chat_of(&["a", "b", "c", "d", "e"]);
    let branched = chat.move_turns(&[id("c"), id("b")], 2).unwrap();
    assert_eq!(said(&chat), ["a-m", "d-m", "b-m", "c-m", "e-m"]);
    assert_eq!((branched.from, branched.copies.len(), chat.turns.len()), (1, 4, 9));
    let moved: Vec<bool> = chat.path().iter().map(|turn| turn.alternates[0].moved()).collect();
    assert_eq!(moved, [false, true, true, true, false], "the run and what it passed over");
    assert_eq!(branch(&chat, "e"), ["a", "b", "c", "d", "e"]);
    assert!(chat.turns[..5].iter().all(|turn| !turn.alternates[0].moved()), "the originals untouched");
    let ids: Vec<Uuid> = chat.path().iter().map(|turn| turn.id).collect();
    chat.move_turns(&[ids[4]], 0).unwrap();
    assert_eq!(said(&chat), ["e-m", "a-m", "d-m", "b-m", "c-m"]);
    let ids: Vec<Uuid> = chat.path().iter().map(|turn| turn.id).collect();
    assert!(matches!(chat.move_turns(&[ids[4]], 5), Err(Error::InvalidTurnIndex)));
    assert!(matches!(chat.move_turns(&[ids[1], ids[3]], 0), Err(Error::InvalidTurnIndex)), "a run with a gap");
    assert!(matches!(chat.move_turns(&[id("b")], 0), Err(Error::TurnNotFound)), "a turn off the path");
    chat.time_modified = None;
    let unmoved = chat.move_turns(&[ids[2]], 2).unwrap();
    assert_eq!((unmoved.from, unmoved.copies.len(), chat.time_modified), (5, 0, None));
}

#[test]
fn operations_act_on_a_turn_where_it_stands() {
    let mut chat = forked("c");
    chat.toggle_turn(id("y")).unwrap();
    assert!(!chat.find_turn(id("y")).unwrap().enabled);
    chat.edit_message(&Config::default(), id("x"), id("x-m"), "Edited.").unwrap();
    assert_eq!(chat.find_message(id("x-m")).unwrap().content(), "Edited.");
    chat.append_message(id("y"), user("y2")).unwrap();
    assert_eq!(path_ids(&chat), ["a", "b", "c"], "the leaf stays");
    chat.cycle_turn_left(id("y")).unwrap();
    assert_eq!(chat.find_turn(id("y")).unwrap().active().unwrap().id(), id("y-m"));
}

#[test]
fn a_label_is_trimmed_and_replaces_the_one_before() {
    let mut chat = forked("c");
    chat.label_turn(&Spot::owned(id("y")), "  checkpoint \t").unwrap();
    assert_eq!(chat.find_turn(id("y")).unwrap().label.as_deref(), Some("checkpoint"));
    assert!(chat.find_turn(id("y")).unwrap().time_modified.is_some());
    assert!(chat.time_modified.is_some());
    chat.unsaved = Unsaved::default();
    chat.time_saved = chat.time_modified;
    let saved = chat.clone();
    chat.label_turn(&Spot::owned(id("y")), "  checkpoint \t").unwrap();
    assert_eq!(chat, saved, "its own label changes nothing");
    assert!(!chat.unsaved(), "nothing to save");
    chat.label_turn(&Spot::owned(id("y")), "the fork").unwrap();
    assert_eq!(chat.find_turn(id("y")).unwrap().label.as_deref(), Some("the fork"));
    let limit = "é".repeat(48);
    chat.label_turn(&Spot::owned(id("a")), &limit).unwrap();
    assert_eq!(chat.find_turn(id("a")).unwrap().label, Some(limit));
    assert!(matches!(chat.label_turn(&Spot::owned(id("zz")), "x"), Err(Error::TurnNotFound)));
}

#[test]
fn a_label_must_be_one_line_within_48_columns() {
    let mut chat = forked("c");
    for blank in ["", " \t\n "] {
        let error = chat.label_turn(&Spot::owned(id("a")), blank).unwrap_err();
        assert!(matches!(error, Error::LabelRequired));
        assert_eq!(error.to_string(), "Label must not be empty.");
    }
    let error = chat.label_turn(&Spot::owned(id("a")), &"日".repeat(25)).unwrap_err();
    assert!(matches!(error, Error::LabelTooLong { width: 50 }));
    assert_eq!(error.to_string(), "Label is 50 columns wide; at most 48 are allowed.");
    for text in ["two\nlines", "a\tb", "bell\u{7}"] {
        let error = chat.label_turn(&Spot::owned(id("a")), text).unwrap_err();
        assert!(matches!(error, Error::LabelNotOneLine { .. }), "{text:?}");
    }
    assert_eq!(
        chat.label_turn(&Spot::owned(id("a")), "two\nlines").unwrap_err().to_string(),
        r#"Label "two\nlines" must be one line without control characters."#
    );
    assert_eq!(chat.find_turn(id("a")).unwrap().label, None);
    assert_eq!(chat.time_modified, None, "a refused label changes nothing");
}

#[test]
fn a_fork_copies_the_path_down_to_the_turn() {
    let mut chat = forked("c");
    chat.name = Some("Tea".to_owned());
    chat.state.participants.persona.preset = "Ada".to_owned();
    chat.label_turn(&Spot::owned(id("b")), "before the fork").unwrap();
    chat.label_turn(&Spot::owned(id("y")), "elsewhere").unwrap();
    chat.append_message(id("x"), user("x2")).unwrap();
    let original = chat.clone();

    let fork = chat.fork(&Spot::owned(id("x"))).unwrap();
    assert_ne!(fork.id, chat.id);
    assert!(uuid_shape(&fork.id), "{} is not a v4 uuid", fork.id);
    assert_eq!(fork.name.as_deref(), Some("Tea"));
    assert_eq!(fork.leaf(), Some(id("x")));
    assert_eq!(path_ids(&fork), ["a", "b", "x"]);
    assert_eq!(turn_ids(&fork), ["a", "b", "x"], "nothing off the path");
    for named in ["a", "b", "x"] {
        assert_eq!(fork.find_turn(id(named)).unwrap(), chat.find_turn(id(named)).unwrap());
    }
    assert_eq!(fork.find_turn(id("b")).unwrap().label.as_deref(), Some("before the fork"));
    assert_eq!(alternate_ids(fork.find_turn(id("x")).unwrap()), ["x-m", "x2"]);
    assert_eq!(fork.state, ashyo::chat::State { leaf: Some(id("x")), ..chat.state.clone() });
    assert_eq!(chat, original, "the original is left as it was");
    assert!(matches!(chat.fork(&Spot::owned(id("zz"))), Err(Error::TurnNotFound)));
    chat.delete_turns(&[id("a")]).unwrap();
    let fork = chat.fork(&Spot { turn: id("c"), via: chat.leaf() }).unwrap();
    assert_eq!(path_ids(&fork), ["b", "c"], "a row read through a link");
    assert_eq!(turn_ids(&fork), ["b", "c"]);

    chat.streaming = true;
    let error = chat.fork(&Spot::owned(id("x"))).unwrap_err();
    assert!(matches!(error, Error::StreamingInProgress));
}

#[test]
fn the_tree_view_changes_without_modifying_the_chat_and_a_fork_keeps_it() {
    let mut chat = forked("c");
    assert_eq!(chat.state.tree_view, TreeViewKind::All, "a new chat's");
    chat.set_tree_view(TreeViewKind::ActiveBranch);
    assert_eq!(chat.state.tree_view, TreeViewKind::ActiveBranch);
    assert_eq!(chat.time_modified, None, "the view is not content");
    assert_eq!(chat.fork(&Spot::owned(id("x"))).unwrap().state.tree_view, TreeViewKind::ActiveBranch);
}

fn transcript() -> Vec<Turn> {
    vec![
        turn("t1", vec![message("m1", Role::User, "Ada"), user("m2")], 0),
        turn(
            "t2",
            vec![
                message("m3", Role::Assistant, "Aria"),
                generated("m4", 0.0, 0.0),
                Message::Model(Box::new(ModelMessage {
                    content: Arc::new(" Last\n reply ".into()),
                    ..model("m5", 2.0, 0.5)
                })),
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
            characters: vec!["Aria".to_owned(), "Assistant".to_owned(), "Narrator".to_owned(),],
        }
    );
    assert_eq!(bundle.state, chat.state);
    assert_eq!(bundle.turns, *chat.turns);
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
    let again = Chat::from_bundle(bundle);
    assert!(again.revision() != chat.revision() && again == chat, "equal content, equal chats, whatever the revision");
}

#[test]
fn from_bundle_ignores_the_derived_metadata() {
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
    assert_eq!(prompt.instruct_template.preset.as_deref(), Some("Raw role labels"));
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

fn uuid_shape(id: impl std::fmt::Display) -> bool {
    let id = id.to_string();
    let bytes = id.as_bytes();
    id.len() == 36
        && [8, 13, 18, 23].iter().all(|&i| bytes[i] == b'-')
        && id.chars().all(|c| c == '-' || c.is_ascii_digit() || ('a'..='f').contains(&c))
        && bytes[14] == b'4'
        && b"89ab".contains(&bytes[19])
}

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

fn full_bundle(turns: Vec<Turn>) -> Bundle {
    let mut bundle = bundle();
    bundle.state.leaf = turns.last().map(|turn| turn.id);
    bundle.turns = shared(chain(turns));
    let state = &mut bundle.state;
    state.connection.preset = Some("Local".to_owned());
    state.connection.overrides = map(json!({"port": 5002}));
    state.samplers.chat_completions.preset = Some("Creative".to_owned());
    state.samplers.chat_completions.overrides = map(json!({"temperature": 1.2}));
    state.samplers.text_completions.preset = Some("Precise".to_owned());
    state.samplers.text_completions.overrides = map(json!({"top_k": 40}));
    state.prompt.system_prompt.preset = Some("Neutral".to_owned());
    state.prompt.system_prompt.overrides = map(json!({"content": "Be terse."}));
    state.prompt.context_template.preset = Some("Story".to_owned());
    state.prompt.instruct_template.preset = Some("Plain".to_owned());
    state.participants.persona.preset = "Ada".to_owned();
    state.participants.persona.overrides = map(json!({"description": "Tired."}));
    state.participants.character.preset = "Aria".to_owned();
    state.participants.character.overrides = map(json!({"scenario": "Tea."}));
    bundle
}

fn saved(name: &str, bundle: &Bundle) -> Store {
    let store = Store::new(scratch::dir(name).join("chat.db"));
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    let bundle = Bundle { meta: Meta { id: bundle::uuid("c").to_string(), ..bundle.meta.clone() }, ..bundle.clone() };
    Chat::from_bundle(bundle).save(&store).unwrap();
    store
}

fn loaded_turns() -> Vec<Turn> {
    vec![turn(
        "t",
        vec![message("a", Role::User, "Ada"), message("b", Role::Assistant, "Aria"), generated("c", 1.0, 0.5)],
        0,
    )]
}

#[test]
fn loading_resets_only_the_selections_whose_items_are_absent() {
    type Remove = fn(&mut Config);
    let cases: [(&str, Remove); 10] = [
        ("connection", |c| c.connection_presets.clear()),
        ("chat_completions", |c| c.sampler_presets.chat_completions.clear()),
        ("text_completions", |c| c.sampler_presets.text_completions.clear()),
        ("system_prompt", |c| c.system_prompts.retain(|i| i.name != "Neutral")),
        ("context_template", |c| c.context_templates.retain(|i| i.name != "Story")),
        ("instruct_template", |c| c.instruct_templates.retain(|i| i.name != "Plain")),
        ("persona", |c| c.personas.retain(|i| i.name != "Ada")),
        ("character", |c| c.characters.retain(|i| i.name != "Aria")),
        ("none", |_| {}),
        ("all", |c| *c = Config::default()),
    ];
    let bundle = full_bundle(loaded_turns());
    let full = Chat::load(&saved("only-full", &bundle), &full_config()).unwrap();
    assert_eq!((&full.state, &*full.turns), (&bundle.state, &bundle.turns), "every item present loads as written");
    let full = full.state;
    let reset = |expected: &mut State, kind: &str| match kind {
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
        "context_template" => expected.prompt.context_template.preset = Some("Default".to_owned()),
        "instruct_template" => expected.prompt.instruct_template.preset = Some("Raw role labels".to_owned()),
        "persona" => {
            expected.participants.persona.preset = "User".to_owned();
            expected.participants.persona.overrides.clear();
        }
        "character" => {
            expected.participants.character.preset = "Assistant".to_owned();
            expected.participants.character.overrides.clear();
        }
        _ => {}
    };
    for (kind, remove) in cases {
        let store = saved(&format!("only-{kind}"), &full_bundle(loaded_turns()));
        let mut config = full_config();
        remove(&mut config);
        let mut chat = Chat::load(&store, &config).unwrap();
        let mut expected = full.clone();
        match kind {
            "all" => cases[..8].iter().for_each(|(kind, _)| reset(&mut expected, kind)),
            kind => reset(&mut expected, kind),
        }
        assert_eq!(chat.state, expected, "{kind}");
        assert_eq!(chat.state.connection.overrides, map(json!({"port": 5002})), "{kind}: overrides stay");
        assert_eq!(*chat.turns, bundle.turns, "{kind}");
        assert_eq!(chat.unsaved(), kind != "none", "{kind}: a normalized state is left to write");
        chat.save(&store).unwrap();
        let written = store.open().unwrap();
        assert_eq!((written.state, written.turns), (expected, bundle.turns.clone()), "{kind}");
    }
}

#[test]
fn loading_a_directory_without_a_chat_fails() {
    let dir = scratch::dir("missing");
    assert!(matches!(Chat::load(&Store::new(dir), &Config::default()), Err(Error::NotAChat { .. })));
}
