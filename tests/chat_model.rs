use std::sync::Arc;

use ashyo::chat::{
    Branched, Bundle, Chat, Direction, Error, Message, Meta, Role, SLOTS, Spot, State, TreeViewKind, Turn, Unsaved,
    hash,
};
use ashyo::config::{Config, Kind};
use ashyo::storage::{Name, Storage};
use serde_json::{Value, json};

use crate::bundle;
use crate::json;
use crate::scratch;

use bundle::{contents, generated, message, name, shared, ts, turn, user, uuid as id};
use json::map;
use uuid::Uuid;

fn chat(mut turns: Vec<Turn>) -> Chat {
    for index in 1..turns.len() {
        turns[index].parent = Some(turns[index - 1].id);
    }
    let mut chat = Chat::new(None);
    chat.state.leaf = turns.last().map(|turn| turn.id);
    chat.turns = Arc::new(shared(turns));
    chat
}

fn chat_of(ids: &[&str]) -> Chat {
    chat(ids.iter().map(|id| turn(id, vec![user(&format!("{id}-m"))], 0)).collect())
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
fn constructors_stamp_the_selected_persona_and_character_or_the_fixed_system_name() {
    let mut chat = Chat::new(None);
    chat.state.select(Kind::Persona, Some("Ada".to_owned()));
    chat.state.select(Kind::Character, Some("Aria".to_owned()));

    let human = Message::human(&chat, &Config::default(), "Hello.".to_owned());
    assert_ne!(human.id, Message::human(&chat, &Config::default(), String::new()).id);
    assert_eq!((human.role, &*human.participant, human.content.as_str()), (Role::User, "Ada", "Hello."));

    let reply = Message::model(&chat, &Config::default());
    assert_eq!((reply.role, &*reply.participant, reply.content.as_str()), (Role::Assistant, "Aria", ""));

    let system = Message::system("The storm passes.".to_owned());
    assert_eq!((system.role, &*system.participant), (Role::System, "System"));
    assert_eq!(*system.content, "The storm passes.");
}

#[test]
fn toggling_marks_the_turn_and_chat() {
    let mut chat = chat_of(&["a"]);
    chat.toggle_turn(id("a")).unwrap();
    assert!(chat.turns[0].hidden);
    assert!(chat.turns[0].time_modified.is_some());
    assert!(chat.time_modified.is_some());
    chat.toggle_turn(id("a")).unwrap();
    assert!(!chat.turns[0].hidden);
}

fn three_alternates() -> Chat {
    chat(vec![turn("t", ["a", "b", "c"].map(user).to_vec(), 0)])
}

#[test]
fn cycling_left_from_the_first_wraps_to_the_last_and_marks_the_turn_modified() {
    let mut chat = three_alternates();
    chat.cycle_turn(id("t"), Direction::Left).unwrap();
    assert_eq!(chat.turns[0].active_message, Some(2));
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
    assert_eq!(cycled, [Some(1), Some(2), Some(0)]);
}

#[test]
fn cycling_a_turn_without_alternates_changes_nothing() {
    let mut chat = self::chat(vec![turn("t", Vec::new(), 0)]);
    chat.cycle_turn(id("t"), Direction::Left).unwrap();
    chat.cycle_turn(id("t"), Direction::Right).unwrap();
    assert_eq!((chat.turns[0].active_message, chat.time_modified), (None, None));
}

#[test]
fn append_message_activates_it() {
    let mut chat = chat_of(&["a"]);
    let message = Message::model(&chat, &Config::default());
    let made = message.id;
    chat.append_message(id("a"), message).unwrap();
    let turn = &chat.turns[0];
    assert_eq!(turn.alternates.iter().map(|message| message.id).collect::<Vec<_>>(), [id("a-m"), made]);
    assert_eq!((turn.active_message, &*turn.alternates[1].participant), (Some(1), "Assistant"));
    assert!(turn.time_modified.is_some() && chat.time_modified.is_some());
}

#[test]
fn editing_marks_the_message_turn_and_chat() {
    let mut chat = chat(vec![turn("t", vec![user("u"), generated("g", 0.0, 0.0)], 0)]);
    chat.change_message(id("t"), id("u"), |message, now| message.edit("  as given\n".to_owned(), now)).unwrap();
    let message = &chat.turns[0].alternates[0];
    assert!(message.reply.is_none(), "a human message");
    assert_eq!(*message.content, "  as given\n");
    assert!(message.time_modified.is_some() && chat.turns[0].time_modified.is_some() && chat.time_modified.is_some());
    assert!(matches!(chat.change_message(id("t"), id("zz"), |_, _| ()), Err(Error::MessageNotFound)));
    assert!(matches!(chat.change_message(id("zz"), id("u"), |_, _| ()), Err(Error::TurnNotFound)));
}

#[test]
fn an_edit_hides_the_stale_counts_and_keeps_the_generation_s_own() {
    let mut message =
        Message { content: Arc::new("A reply.".into()), content_tokens: Some(2), ..generated("m", 0.0, 0.0) };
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
    chat.change_message(id("t"), id("m"), |message, _| message.reply_mut().reasoning = Arc::new("Rethought.".into()))
        .unwrap();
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
    assert_eq!(chat(vec![turn("t", Vec::new(), 0)]).meta().last_message_excerpt, "");
    let first = Message { content: Arc::new("first".into()), ..message("a", Role::User, "User") };
    let active = Message { content: Arc::new("  Hello,\n\n  there. ".into()), ..message("b", Role::User, "User") };
    let chat = chat(vec![turn("s", vec![first.clone()], 0), turn("t", vec![first, active], 1)]);
    assert_eq!(chat.meta().last_message_excerpt, "Hello, there.");
}

#[test]
fn only_a_model_message_has_a_duration() {
    assert_eq!(user("a").duration(), 0.0);
    assert_eq!(generated("g", 1.5, 0.25).duration(), 1.75);
    assert_eq!(Chat::new(None).meta().duration, 0);
}

#[test]
fn a_chats_duration_rounds_the_sum_of_its_active_messages() {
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
    for (durations, rounded) in [(&[1.25, 1.25], 2), (&[1.75, 1.75], 4), (&[1.2, 0.2], 1)] {
        assert_eq!(chat_with(durations).meta().duration, rounded, "{durations:?}");
    }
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
fn the_path_is_the_leaf_and_its_ancestors_root_first() {
    let chat = forked("y");
    assert_eq!(path_ids(&chat), ["a", "b", "x", "y"]);
    assert_eq!((chat.item_count(), chat.tail_turn().unwrap().id), (4, id("y")));
}

#[test]
fn a_turn_off_the_path_is_numbered_along_its_own_branch() {
    let chat = forked("c");
    assert_eq!(path_ids(&chat), ["a", "b", "c"]);
    assert_eq!((chat.turn_position(id("y")).unwrap(), chat.turn_position(id("c")).unwrap()), (3, 2));
}

#[test]
fn no_leaf_is_an_empty_path_that_keeps_every_branch() {
    let mut chat = forked("c");
    chat.state.leaf = None;
    assert!(chat.path().is_empty() && chat.tail_turn().is_none());
    assert_eq!((chat.item_count(), chat.meta().last_message_excerpt.as_str()), (0, ""));
    assert_eq!(chat.turns.len(), 5, "every branch is kept");
}

#[test]
fn a_first_registered_turn_is_a_root_and_the_leaf() {
    let mut chat = Chat::new(None);
    assert_eq!(chat.leaf(), None);
    chat.register_turn(child("a", Some("stale")));
    assert_eq!(parent(&chat, "a"), None);
    assert_eq!((chat.leaf(), chat.time_modified.is_some()), (Some(id("a")), true));
}

#[test]
fn registering_appends_the_turn_to_the_path_as_its_leaf() {
    let mut chat = Chat::new(None);
    chat.register_turn(child("a", None));
    chat.register_turn(child("b", None));
    assert_eq!((parent(&chat, "b").as_deref(), chat.leaf()), (Some("a"), Some(id("b"))));
    assert_eq!(path_ids(&chat), ["a", "b"]);
}

#[test]
fn switching_moves_only_the_leaf() {
    let mut chat = chat_of(&["a", "b", "c"]);
    chat.switch_leaf(Some(id("a"))).unwrap();
    assert_eq!(path_ids(&chat), ["a"]);
    assert_eq!(chat.time_modified, None, "nothing but the leaf changes");
}

#[test]
fn a_new_turn_after_a_switch_branches_off_keeping_the_old_branch() {
    let mut chat = chat_of(&["a", "b", "c"]);
    chat.switch_leaf(Some(id("a"))).unwrap();
    chat.register_turn(child("x", None));
    assert_eq!((parent(&chat, "x").as_deref(), parent(&chat, "b").as_deref()), (Some("a"), Some("a")));
    assert_eq!(path_ids(&chat), ["a", "x"]);
    assert_eq!(turn_ids(&chat), ["a", "b", "c", "x"], "the old branch is kept");
}

#[test]
fn switching_to_a_leaf_or_an_inner_turn_takes_the_path_down_to_it() {
    let mut chat = chat_of(&["a", "b", "c"]);
    chat.switch_leaf(Some(id("b"))).unwrap();
    assert_eq!(path_ids(&chat), ["a", "b"], "an inner turn");
    chat.switch_leaf(Some(id("c"))).unwrap();
    assert_eq!(path_ids(&chat), ["a", "b", "c"]);
}

#[test]
fn switching_to_no_turn_empties_the_path_and_a_new_turn_starts_a_root() {
    let mut chat = chat_of(&["a", "b", "c"]);
    chat.switch_leaf(None).unwrap();
    assert!(chat.path().is_empty(), "the chat itself");
    chat.register_turn(child("r", None));
    assert_eq!(parent(&chat, "r"), None);
    assert_eq!(path_ids(&chat), ["r"]);
}

#[test]
fn switching_to_an_unknown_turn_changes_nothing() {
    let mut chat = chat_of(&["a", "b", "c"]);
    let error = chat.switch_leaf(Some(id("zz"))).unwrap_err();
    assert!(matches!(error, Error::TurnNotFound));
    assert_eq!(chat.leaf(), Some(id("c")));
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
    chat.path().into_iter().map(|turn| turn.active().unwrap().content.split_whitespace().next().unwrap()).collect()
}

#[test]
fn a_change_named_by_a_turn_or_message_a_copy_replaced_lands_on_the_active_branch_s_copy() {
    let mut chat = forked("y");
    chat.append_message(id("y"), user("y-n")).unwrap();
    chat.delete_turns(&[id("a")]).unwrap();
    let shared = chat.find_turn(id("y")).unwrap().clone();
    chat.cycle_turn(id("y"), Direction::Left).unwrap();
    let copy = chat.path().last().unwrap().id;
    chat.change_message(copy, id("y-n"), |message, _| *message = user("y-edited")).unwrap();
    chat.append_message(id("y"), user("y-o")).unwrap();
    assert_eq!(chat.find_turn(id("y")).unwrap(), &shared, "the branch it was shared with as it was");
    let own = chat.path().last().unwrap().alternates.iter().map(|message| message.id).collect::<Vec<_>>();
    assert_eq!((own.len(), own[1], own[2]), (3, id("y-edited"), id("y-o")), "both changes on the copy");
    let mut cycled = forked("y");
    cycled.delete_turns(&[id("a")]).unwrap();
    cycled.append_message(id("y"), user("y-n")).unwrap();
    cycled.cycle_turn(id("y"), Direction::Left).unwrap();
    assert_eq!(cycled.path().last().unwrap().active_message, Some(0), "a cycle naming the shared turn cycles its copy");
}

fn deleted() -> (Chat, Branched) {
    let mut chat = forked("y");
    chat.label_turn(&Spot::owned(id("x")), "kept").unwrap();
    let branched = chat.delete_turns(&[id("b"), id("zz"), id("c")]).unwrap();
    (chat, branched)
}

#[test]
fn a_delete_leaves_the_path_as_a_branch_and_shares_the_rest() {
    let (chat, branched) = deleted();
    assert_eq!(said(&chat), ["a-m", "x-m", "y-m"]);
    let copies = vec![(id("x"), id("x")), (id("y"), id("y"))];
    assert_eq!(branched, Branched { from: 1, copies }, "the rest shared, not copied");
    assert_eq!(path_ids(&chat), ["a", "x", "y"]);
}

#[test]
fn a_deletes_branch_ends_on_one_link_row_sharing_the_rest() {
    let (chat, _) = deleted();
    let link = chat.find_turn(chat.leaf().unwrap()).unwrap();
    let stretch = link.shares.as_ref().expect("the branch ends on its link");
    assert_eq!((stretch.first, stretch.last, link.parent), (id("x"), id("y"), Some(id("a"))));
    assert!(link.alternates.is_empty() && link.active_message.is_none());
    assert_eq!(chat.turns.len(), 6, "one link row, whatever the length of the rest");
}

#[test]
fn a_delete_keeps_the_path_it_left_as_a_branch_and_numbers_along_the_new_one() {
    let (chat, _) = deleted();
    assert_eq!(branch(&chat, "y"), ["a", "b", "x", "y"], "the path it left");
    assert_eq!(branch(&chat, "c"), ["a", "b", "c"]);
    assert_eq!((chat.turn_position(id("y")).unwrap(), chat.item_count()), (2, 3), "numbered along the branch");
    assert!(chat.time_modified.is_some());
}

#[test]
fn a_delete_through_a_link_adds_one_link_for_both_from_the_root() {
    let (mut chat, _) = deleted();
    let before = chat.turns.len();
    chat.delete_turns(&[id("a"), id("x")]).unwrap();
    assert_eq!((said(&chat), chat.turns.len()), (vec!["y-m"], before + 1), "one link for both, through the first");
    assert_eq!(chat.find_turn(chat.leaf().unwrap()).unwrap().parent, None);
}

#[test]
fn a_delete_naming_no_turn_on_the_path_is_refused() {
    let (mut chat, _) = deleted();
    assert!(matches!(chat.delete_turns(&[id("zz"), id("c")]), Err(Error::TurnNotFound)));
}

#[test]
fn a_delete_with_gaps_costs_a_link_for_each_run_between_them_and_a_split_wherever_one_ends() {
    let mut chat = chat_of(&["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11"]);
    chat.delete_turns(&[id("3")]).unwrap();
    let rows = chat.turns.len();
    chat.delete_turns(&[id("7"), id("9")]).unwrap();
    assert_eq!(chat.turns.len(), rows + 4, "a link for each run, and the shared link cut once before each gap");
}

fn linked() -> (Config, Chat, Spot, usize) {
    let config = Config::default();
    let mut chat = chat(["m1", "m2", "m3", "m4", "m5", "m6", "m7"].map(|id| child(id, None)).to_vec());
    chat.delete_turns(&[id("m1")]).unwrap();
    let inside = Spot { turn: id("m4"), via: chat.leaf() };
    chat.switch_leaf(Some(id("m7"))).unwrap();
    chat.move_turns(&[id("m4")], 2).unwrap();
    let rows = chat.turns.len();
    let (turn, own) = (chat.path()[2].id, chat.path()[2].alternates[0].id);
    chat.edit_message(&config, turn, own, "b4").unwrap();
    (config, chat, inside, rows)
}

fn edited_through_links() -> (Chat, Spot, usize) {
    let (config, mut chat, inside, rows) = linked();
    chat.edit_message(&config, id("m2"), id("m2-m"), "b2").unwrap();
    chat.edit_message(&config, id("m6"), id("m6-m"), "b6").unwrap();
    (chat, inside, rows)
}

#[test]
fn an_edit_of_a_turn_nothing_borrows_changes_it_in_place() {
    let (_, chat, _, rows) = linked();
    let read = (said(&chat), chat.turns.len());
    assert_eq!(read, (vec!["m1-m", "m2-m", "b4", "m3-m", "m5-m", "m6-m", "m7-m"], rows));
}

#[test]
fn an_edit_copies_its_turn_into_the_one_link_that_borrows_it() {
    let (config, mut chat, _, rows) = linked();
    chat.edit_message(&config, id("m2"), id("m2-m"), "b2").unwrap();
    assert_eq!(chat.turns.len(), rows + 1);
}

#[test]
fn an_edit_inside_a_link_copies_the_turn_and_splits_the_link_around_it() {
    let (chat, _, rows) = edited_through_links();
    assert_eq!(said(&chat), ["m1-m", "b2", "b4", "m3-m", "m5-m", "b6", "m7-m"]);
    assert_eq!(chat.turns.len(), rows + 3);
}

#[test]
fn the_branch_owning_the_edited_turns_through_parents_changes_in_place() {
    let (mut chat, _, _) = edited_through_links();
    chat.switch_leaf(Some(id("m7"))).unwrap();
    assert_eq!(said(&chat), ["m1-m", "b2", "m3-m", "m4-m", "m5-m", "m6-m", "m7-m"]);
}

#[test]
fn a_switch_inside_a_link_splits_it_with_one_row_holding_the_turn_as_it_was() {
    let (mut chat, inside, _) = edited_through_links();
    chat.switch_leaf(Some(id("m7"))).unwrap();
    let rows = chat.turns.len();
    chat.switch_to(Some(&inside)).unwrap();
    assert_eq!((said(&chat), chat.turns.len()), (vec!["m2-m", "m3-m", "m4-m"], rows + 1));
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

fn moved() -> (Chat, Branched) {
    let mut chat = chat_of(&["a", "b", "c", "d", "e"]);
    let branched = chat.move_turns(&[id("c"), id("b")], 2).unwrap();
    (chat, branched)
}

fn path_turn_ids(chat: &Chat) -> Vec<Uuid> {
    chat.path().iter().map(|turn| turn.id).collect()
}

#[test]
fn a_move_makes_one_branch_of_copies() {
    let (chat, branched) = moved();
    assert_eq!(said(&chat), ["a-m", "d-m", "b-m", "c-m", "e-m"]);
    assert_eq!((branched.from, branched.copies.len(), chat.turns.len()), (1, 4, 9));
}

#[test]
fn a_move_marks_what_changed_place_as_moved_and_keeps_the_originals() {
    let (chat, _) = moved();
    let moved: Vec<bool> = chat.path().iter().map(|turn| turn.alternates[0].moved).collect();
    assert_eq!(moved, [false, true, true, true, false], "the run and what it passed over");
    assert_eq!(branch(&chat, "e"), ["a", "b", "c", "d", "e"]);
    assert!(chat.turns[..5].iter().all(|turn| !turn.alternates[0].moved), "the originals untouched");
}

#[test]
fn a_move_to_the_front_puts_the_turn_first() {
    let (mut chat, _) = moved();
    chat.move_turns(&[path_turn_ids(&chat)[4]], 0).unwrap();
    assert_eq!(said(&chat), ["e-m", "a-m", "d-m", "b-m", "c-m"]);
}

#[test]
fn a_move_past_the_end_of_a_run_with_a_gap_or_of_a_turn_off_the_path_is_refused() {
    let (mut chat, _) = moved();
    let ids = path_turn_ids(&chat);
    assert!(matches!(chat.move_turns(&[ids[4]], 5), Err(Error::InvalidTurnIndex)));
    assert!(matches!(chat.move_turns(&[ids[1], ids[3]], 0), Err(Error::InvalidTurnIndex)), "a run with a gap");
    assert!(matches!(chat.move_turns(&[id("b")], 0), Err(Error::TurnNotFound)), "a turn off the path");
}

#[test]
fn a_move_in_place_changes_nothing() {
    let (mut chat, _) = moved();
    chat.time_modified = None;
    let unmoved = chat.move_turns(&[path_turn_ids(&chat)[2]], 2).unwrap();
    assert_eq!((unmoved.from, unmoved.copies.len(), chat.time_modified), (5, 0, None));
}

#[test]
fn operations_act_on_a_turn_where_it_stands() {
    let mut chat = forked("c");
    chat.toggle_turn(id("y")).unwrap();
    assert!(chat.find_turn(id("y")).unwrap().hidden);
    chat.edit_message(&Config::default(), id("x"), id("x-m"), "Edited.").unwrap();
    assert_eq!(chat.find_message(id("x-m")).unwrap().content.as_str(), "Edited.");
    chat.append_message(id("y"), user("y2")).unwrap();
    assert_eq!(path_ids(&chat), ["a", "b", "c"], "the leaf stays");
    chat.cycle_turn(id("y"), Direction::Left).unwrap();
    assert_eq!(chat.find_turn(id("y")).unwrap().active().unwrap().id, id("y-m"));
}

fn checkpoint() -> Chat {
    let mut chat = forked("c");
    chat.label_turn(&Spot::owned(id("y")), "  checkpoint \t").unwrap();
    chat
}

fn label(chat: &Chat, turn: &str) -> Option<String> {
    chat.find_turn(id(turn)).unwrap().label.clone()
}

#[test]
fn a_label_is_trimmed_and_marks_its_turn_and_chat_modified() {
    let chat = checkpoint();
    assert_eq!(label(&chat, "y").as_deref(), Some("checkpoint"));
    assert!(chat.find_turn(id("y")).unwrap().time_modified.is_some());
    assert!(chat.time_modified.is_some());
}

#[test]
fn a_turns_own_label_again_changes_nothing() {
    let mut chat = checkpoint();
    chat.unsaved = Unsaved::default();
    let saved = contents(&chat);
    chat.label_turn(&Spot::owned(id("y")), "  checkpoint \t").unwrap();
    assert_eq!(contents(&chat), saved);
    assert!(!chat.unsaved(), "nothing to save");
}

#[test]
fn a_label_replaces_the_one_before_and_may_fill_48_columns() {
    let mut chat = checkpoint();
    chat.label_turn(&Spot::owned(id("y")), "the fork").unwrap();
    assert_eq!(label(&chat, "y").as_deref(), Some("the fork"));
    let limit = "é".repeat(48);
    chat.label_turn(&Spot::owned(id("a")), &limit).unwrap();
    assert_eq!(label(&chat, "a"), Some(limit));
    assert!(matches!(chat.label_turn(&Spot::owned(id("zz")), "x"), Err(Error::TurnNotFound)));
}

fn label_a(chat: &mut Chat, text: &str) -> Error {
    chat.label_turn(&Spot::owned(id("a")), text).unwrap_err()
}

#[test]
fn a_blank_label_is_refused() {
    let mut chat = forked("c");
    for blank in ["", " \t\n "] {
        let error = label_a(&mut chat, blank);
        assert!(matches!(error, Error::LabelRequired));
        assert_eq!(error.to_string(), "Label must not be empty.");
    }
}

#[test]
fn a_label_wider_than_48_columns_is_refused() {
    let error = label_a(&mut forked("c"), &"日".repeat(25));
    assert!(matches!(error, Error::LabelTooLong { width: 50 }));
    assert_eq!(error.to_string(), "Label is 50 columns wide; at most 48 are allowed.");
}

#[test]
fn a_label_of_more_than_one_line_or_with_a_control_character_is_refused() {
    let mut chat = forked("c");
    for text in ["two\nlines", "a\tb", "bell\u{7}"] {
        assert!(matches!(label_a(&mut chat, text), Error::LabelNotOneLine { .. }), "{text:?}");
    }
    let refused = r#"Label "two\nlines" must be one line without control characters."#;
    assert_eq!(label_a(&mut chat, "two\nlines").to_string(), refused);
}

#[test]
fn a_refused_label_changes_nothing() {
    let mut chat = forked("c");
    for text in ["", &"日".repeat(25), "two\nlines"] {
        label_a(&mut chat, text);
    }
    assert_eq!(chat.find_turn(id("a")).unwrap().label, None);
    assert_eq!(chat.time_modified, None);
}

fn fork_setup() -> Chat {
    let mut chat = forked("c");
    chat.name = Some("Tea".to_owned());
    chat.state.select(Kind::Persona, Some("Ada".to_owned()));
    chat.label_turn(&Spot::owned(id("b")), "before the fork").unwrap();
    chat.label_turn(&Spot::owned(id("y")), "elsewhere").unwrap();
    chat.append_message(id("x"), user("x2")).unwrap();
    chat
}

#[test]
fn a_fork_is_a_new_chat_named_as_its_original_ending_at_the_turn() {
    let chat = fork_setup();
    let fork = chat.fork(&Spot::owned(id("x"))).unwrap();
    assert_ne!(fork.id, chat.id);
    assert!(uuid_shape(&fork.id), "{} is not a v4 uuid", fork.id);
    assert_eq!((fork.name.as_deref(), fork.leaf()), (Some("Tea"), Some(id("x"))));
    assert_eq!(fork.state, ashyo::chat::State { leaf: Some(id("x")), ..chat.state.clone() });
}

#[test]
fn a_fork_copies_the_path_down_to_the_turn() {
    let chat = fork_setup();
    let fork = chat.fork(&Spot::owned(id("x"))).unwrap();
    assert_eq!(path_ids(&fork), ["a", "b", "x"]);
    assert_eq!(turn_ids(&fork), ["a", "b", "x"], "nothing off the path");
    for named in ["a", "b", "x"] {
        assert_eq!(fork.find_turn(id(named)).unwrap(), chat.find_turn(id(named)).unwrap());
    }
    assert_eq!(fork.find_turn(id("b")).unwrap().label.as_deref(), Some("before the fork"));
    let alternate_ids: Vec<String> =
        fork.find_turn(id("x")).unwrap().alternates.iter().map(|message| name(message.id)).collect();
    assert_eq!(alternate_ids, ["x-m", "x2"]);
}

#[test]
fn a_fork_leaves_its_original_as_it_was() {
    let chat = fork_setup();
    let original = contents(&chat);
    chat.fork(&Spot::owned(id("x"))).unwrap();
    assert_eq!(contents(&chat), original);
}

#[test]
fn a_fork_reads_a_row_through_a_link() {
    let mut chat = fork_setup();
    chat.delete_turns(&[id("a")]).unwrap();
    let fork = chat.fork(&Spot { turn: id("c"), via: chat.leaf() }).unwrap();
    assert_eq!(path_ids(&fork), ["b", "c"]);
    assert_eq!(turn_ids(&fork), ["b", "c"]);
}

#[test]
fn a_fork_of_an_unknown_turn_or_while_streaming_is_refused() {
    let mut chat = fork_setup();
    assert!(matches!(chat.fork(&Spot::owned(id("zz"))), Err(Error::TurnNotFound)));
    chat.streaming = true;
    assert!(matches!(chat.fork(&Spot::owned(id("x"))).unwrap_err(), Error::StreamingInProgress));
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
                Message { content: Arc::new(" Last\n reply ".into()), ..generated("m5", 2.0, 0.5) },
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
fn a_bundle_reads_into_a_chat_as_written_under_a_revision_of_its_own() {
    let bundle = written_bundle();
    let chat = Chat::from_bundle(bundle.clone());
    assert_eq!((chat.id.as_str(), chat.name.as_deref()), ("c", Some("Tea")));
    assert_eq!(contents(&chat), bundle);
    assert_ne!(Chat::from_bundle(bundle).revision(), chat.revision(), "equal content, its own revision");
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
    let id = uuid_shape(&chat.id);
    assert!(id, "{} is not a v4 uuid", chat.id);
    assert_eq!((chat.name.as_deref(), chat.time_modified, chat.turns.is_empty()), (Some("Tea"), None, true));
    let kinds = [Kind::Connection, Kind::ChatCompletions, Kind::TextCompletions, Kind::Persona, Kind::Character];
    assert_eq!(kinds.map(|kind| chat.state.selection(kind)), [None, None, None, Some("User"), Some("Assistant")]);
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
        vec![message("a", Role::User, "Ada"), message("b", Role::Assistant, "Aria"), generated("c", 1.0, 0.5)],
        0,
    )];
    let (memory, runtime) = scratch::seeded(&full_config);
    let id = runtime.create_chat(false);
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
