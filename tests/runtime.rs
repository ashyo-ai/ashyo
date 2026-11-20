use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use ashyo::chat::{self, Bundle, Chat, Message, Meta, Patch, Role, SettingsPatch, Spot, Turn};
use ashyo::config::{ColorScheme, Config, GenerationType, Kind};
use ashyo::context::{EvictionRun, EvictionStrategy, ItemizationStatus};
use ashyo::prompt::CandidateKind;
use ashyo::provider::{koboldcpp, openrouter};
use ashyo::runtime::{Answer, Branching, CatalogEntry, Direction, Error, Runtime, StreamEvent};
use ashyo::settings_patch;
use ashyo::storage::{Name, Stamp, Storage};
use ashyo::transcript::Format;
use ashyo::view::GreetingChange;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::bundle;
use crate::estimate;
use crate::http;
use crate::json;
use crate::logs;
use crate::memory::Memory;
use crate::scratch;
use crate::staging;

use bundle::{contents, sorted, user_turn, uuid};
use estimate::{NoCounts, estimated, full_snapshot};
use http::{Gate, Routes};
use json::map;
use staging::{
    STUB_ACCOUNT, add_model_turn, add_user_turn, compatible_chat, llamacpp_chat, openrouter_chat, scalar,
    set_connection, sql, stage_stub_account, turn_view, wait_refreshed,
};

#[test]
fn prepare_loads_the_defaults_on_a_first_run() {
    let (memory, runtime) = scratch::prepared();
    assert!(!memory.exists(Name::Config));
    assert_eq!(runtime.config().to_value(), Config::default().to_value());
    assert!(runtime.list_chats().is_empty());
    assert!(runtime.first_run(), "no config file");
}

#[test]
fn prepare_fails_on_an_invalid_config() {
    let memory = Memory::default();
    memory.write(Name::Config, "{").unwrap();
    assert!(Runtime::prepare(memory.storage(), Arc::new(http::Routes::default())).is_err());
}

struct Cataloged {
    memory: Memory,
    runtime: Runtime,
    mark: usize,
    unnamed: (String, String, Meta),
    damaged: String,
    coffee: (String, Meta),
}

fn cataloged() -> Cataloged {
    let (memory, runtime) = scratch::prepared();
    let (unnamed, damaged) = (runtime.create_chat(false), runtime.create_chat(false));
    let coffee = runtime.create_chat(false);
    runtime.rename_chat(&coffee, "Coffee").unwrap();
    for id in [&unnamed, &damaged, &coffee] {
        runtime.close_chat(id).unwrap();
    }
    let name = |id: &str| scratch::saved(&runtime, id);
    let (unnamed_name, damaged_name, written_coffee) = (name(&unnamed), name(&damaged), name(&coffee));
    drop(runtime);
    memory.rename(&written_coffee, "coffee.db");
    let version = |connection: rusqlite::Connection| Ok(connection.pragma_update(None, "user_version", 11)?);
    memory.publish(Name::Chat("newer.db"), Box::new(version)).unwrap();
    memory.publish(Name::Chat("broken.db"), Box::new(|_| Ok(()))).unwrap();
    memory.fail(Name::Chat("broken.db"), Some("file is not a database"));
    let capitals = "UPDATE chat SET state = json_set(state, '$.leaf', ?1)";
    let leaf = uuid("leaf").to_string().to_uppercase();
    memory.connection(&damaged_name).execute(capitals, [leaf]).unwrap();
    let [unnamed_meta, coffee_meta] =
        [unnamed_name.as_str(), "coffee.db"].map(|name| memory.store(name).open().unwrap().meta);
    let mark = logs::mark();
    let runtime = scratch::prepare(&memory);
    Cataloged {
        memory,
        runtime,
        mark,
        unnamed: (unnamed, unnamed_name, unnamed_meta),
        damaged: damaged_name,
        coffee: (coffee, coffee_meta),
    }
}

#[test]
fn the_catalog_skips_a_newer_broken_or_invalid_chat_with_one_warning_each() {
    let Cataloged { mark, damaged, .. } = cataloged();
    let skipped = "Skipped chat newer.db: chat newer.db has format version 11, not the 10 this app reads";
    assert_eq!(logs::reports_since(mark, skipped), [format!("WARN ashyo::runtime::catalog {skipped}")]);
    assert_eq!(logs::reports_since(mark, "Skipped chat broken.db: chat database").len(), 1);
    let skipped = logs::reports_since(mark, &format!("Skipped chat {damaged}: "));
    let named = |report: &String| report.ends_with("invalid value for chat field at state.leaf");
    assert!(matches!(&skipped[..], [report] if named(report)), "a leaf in capitals: {skipped:?}");
}

#[test]
fn the_catalog_holds_every_readable_chat_under_its_file_and_stamp() {
    let Cataloged { memory, runtime, unnamed, coffee, .. } = cataloged();
    let mut ids: Vec<String> = runtime.list_chats().into_iter().map(|entry| entry.meta.id).collect();
    ids.sort_unstable();
    assert_eq!(ids, sorted(vec![unnamed.0, coffee.0.clone()]));
    let entry = scratch::listed(&runtime, &coffee.0).unwrap();
    assert_eq!((entry.display_name.as_str(), entry.name.as_str()), ("Coffee", "coffee.db"));
    assert_eq!((entry.meta, entry.stamp), (coffee.1, memory.stamp(Name::Chat("coffee.db"))));
}

#[test]
fn an_unnamed_chat_is_listed_under_its_file_name_without_db_and_never_saved() {
    let Cataloged { runtime, unnamed: (id, name, meta), .. } = cataloged();
    let entry = scratch::listed(&runtime, &id).unwrap();
    assert_eq!(entry.meta, meta);
    let stem = name.trim_end_matches(".db").to_owned();
    assert_eq!((entry.meta.name, entry.display_name), (None, stem));
}

#[test]
fn a_chat_converted_to_another_format_version_is_refused_by_an_open_an_export_and_a_rename() {
    let (memory, runtime) = scratch::prepared();
    let id = runtime.create_chat(false);
    runtime.close_chat(&id).unwrap();
    let name = scratch::saved(&runtime, &id);
    memory.connection(&name).pragma_update(None, "user_version", 9).unwrap();
    let refused = format!("chat {name} has format version 9, not the 10 this app reads");
    let opened = runtime.open_chat(&id).map(|chat| chat.id);
    assert!(matches!(&opened, Err(error) if error.to_string() == refused), "{opened:?}");
    let exported = runtime.export_transcript(&id, "Tea", Format::Markdown);
    assert!(matches!(&exported, Err(error) if error.to_string() == refused), "{exported:?}");
    let renamed = runtime.rename_chat(&id, "Coffee");
    assert!(matches!(&renamed, Err(error) if error.to_string() == refused), "{renamed:?}");
}

struct Written {
    memory: Memory,
    runtime: Runtime,
    modified: String,
    never_saved: String,
    unmodified: (String, CatalogEntry, Stamp),
    untouched: String,
}

fn written() -> Written {
    let (memory, runtime) = scratch::prepared();
    let (modified, unmodified) = (runtime.create_chat(false), runtime.create_chat(false));
    for id in [&modified, &unmodified] {
        runtime.close_chat(id).unwrap();
    }
    runtime.flush();
    runtime.open_chat(&modified).unwrap();
    runtime.open_chat(&unmodified).unwrap();
    runtime.with_chat(&modified, Chat::mark_modified).unwrap();
    let before = scratch::listed(&runtime, &unmodified).unwrap();
    let stamp = memory.stamp(Name::Chat(&before.name));
    let never_saved = runtime.create_chat(false);
    runtime.with_chat(&never_saved, Chat::mark_modified).unwrap();
    let untouched = runtime.create_chat(false);
    runtime.flush();
    Written { memory, runtime, modified, never_saved, unmodified: (unmodified, before, stamp), untouched }
}

#[test]
fn the_writer_saves_a_changed_chat_whole_and_lists_it() {
    let Written { memory, runtime, modified, never_saved, .. } = written();
    for id in [modified.as_str(), never_saved.as_str()] {
        let chat = runtime.open_chat(id).unwrap();
        let saved = memory.store(&scratch::listed(&runtime, id).unwrap().name).open().unwrap();
        assert!(!chat.unsaved());
        assert_eq!(scratch::listed(&runtime, id).unwrap().meta, saved.meta);
        assert_eq!(saved, contents(&chat));
    }
}

#[test]
fn the_writer_leaves_an_unchanged_chat_unwritten() {
    let Written { memory, runtime, unmodified: (id, before, stamp), untouched, .. } = written();
    assert_eq!(memory.stamp(Name::Chat(&before.name)), stamp);
    assert_eq!(scratch::listed(&runtime, &id).unwrap(), before);
    assert!(scratch::listed(&runtime, &untouched).is_none());
}

fn saved(runtime: &Runtime, id: &str) -> Bundle {
    scratch::backing().store(&scratch::saved(runtime, id)).open().unwrap()
}

#[test]
fn a_new_chat_is_neither_stored_listed_nor_deletable_until_saved() {
    let (memory, runtime) = scratch::prepared();
    runtime.close_chat("nothing").unwrap();
    let id = runtime.create_chat(false);
    assert!(memory.names().is_empty() && runtime.list_chats().is_empty());
    assert!(matches!(runtime.delete_chat(&id), Err(Error::ChatNotFound)), "unsaved, there is nothing to delete");
    assert!(runtime.open_chat(&id).is_ok());
}

fn lived() -> (Memory, Runtime, String, Chat, Bundle) {
    let (memory, runtime) = scratch::prepared();
    let id = runtime.create_chat(false);
    let created = runtime.open_chat(&id).unwrap();
    runtime
        .with_chat(&id, |chat| {
            let message = Message::human(chat, &Config::default(), "Hello.".to_owned());
            let turn = Turn::new(message);
            let turn_id = turn.id;
            chat.register_turn(turn);
            let reply = Message::model(chat, &Config::default());
            chat.append_message(turn_id, reply).unwrap();
        })
        .unwrap();
    runtime.close_chat(&id).unwrap();
    let bundle = saved(&runtime, &id);
    (memory, runtime, id, created, bundle)
}

#[test]
fn a_closed_chat_is_saved_under_its_creation_time_in_utc_and_its_id() {
    let (memory, runtime, id, created, bundle) = lived();
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)));
    let name = format!("{}_{}.db", created.time_created.jiff().strftime("%Y-%m-%d_%H-%M-%SZ"), &id[..8]);
    assert_eq!(memory.names(), [name]);
    assert_eq!(bundle.meta.turn_count, 1);
    assert_eq!(scratch::listed(&runtime, &id).unwrap().meta, bundle.meta);
}

#[test]
fn a_saved_chat_reopens_as_written_and_again_while_it_is_open() {
    let (_, runtime, id, _, bundle) = lived();
    assert_eq!(contents(&runtime.open_chat(&id).unwrap()), bundle);
    assert_eq!(contents(&runtime.open_chat(&id).unwrap()), bundle, "and again while it is open");
}

#[test]
fn a_deleted_chat_leaves_no_file_or_listing_and_is_found_no_more() {
    let (memory, runtime, id, _, _) = lived();
    runtime.delete_chat(&id).unwrap();
    assert!(memory.names().is_empty() && runtime.list_chats().is_empty());
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)));
    for error in [runtime.delete_chat(&id).unwrap_err(), runtime.open_chat(&id).unwrap_err()] {
        assert!(matches!(error, Error::ChatNotFound));
        assert_eq!(error.to_string(), "Chat not found.");
    }
}

fn normalized() -> (Runtime, String, Chat) {
    let runtime = scratch::runtime();
    let id = runtime.create_chat(false);
    runtime
        .with_chat(&id, |chat| {
            chat.state.select(Kind::Persona, Some("Ada".to_owned()));
            chat.state.select(Kind::Character, Some("Aria".to_owned()));
        })
        .unwrap();
    runtime.close_chat(&id).unwrap();
    runtime.flush();
    let chat = runtime.open_chat(&id).unwrap();
    (runtime, id, chat)
}

#[test]
fn opening_normalizes_a_chat_and_writes_its_state_as_no_modification() {
    let (runtime, id, chat) = normalized();
    let selections = (chat.state.selection(Kind::Persona), chat.state.selection(Kind::Character));
    assert_eq!(selections, (Some("User"), Some("Assistant")));
    let saved = saved(&runtime, &id);
    assert_eq!(saved.state, chat.state);
    assert_eq!(saved.meta.time_modified, None, "normalizing is no modification");
}

#[test]
fn an_open_chat_is_normalized_again_on_the_next_open() {
    let (runtime, id, _) = normalized();
    runtime
        .with_chat(&id, |chat| {
            chat.state.select(Kind::Persona, Some("Nobody".to_owned()));
            chat.state.select(Kind::SystemPrompt, Some("Missing".to_owned()));
        })
        .unwrap();
    let chat = runtime.open_chat(&id).unwrap();
    let selections = (chat.state.selection(Kind::Persona), chat.state.selection(Kind::SystemPrompt));
    assert_eq!(selections, (Some("User"), Some("Default")));
    assert_eq!(saved(&runtime, &id).state, chat.state);
}

#[test]
fn a_new_untouched_chat_is_normalized_and_waits_for_a_change_or_its_close_to_be_written() {
    let runtime = scratch::runtime();
    let id = runtime.create_chat(false);
    runtime.open_chat(&id).unwrap();
    runtime.with_chat(&id, |chat| chat.state.select(Kind::Character, Some("Nobody".to_owned()))).unwrap();
    let chat = runtime.open_chat(&id).unwrap();
    assert_eq!(chat.state.selection(Kind::Character), Some("Assistant"));
    runtime.flush();
    assert!(scratch::listed(&runtime, &id).is_none());
    runtime.close_chat(&id).unwrap();
    assert_eq!(saved(&runtime, &id).state, chat.state);
}

#[test]
fn a_temporary_chat_is_normalized_in_memory_only() {
    let (memory, runtime) = scratch::prepared();
    let id = runtime.create_chat(true);
    runtime.with_chat(&id, |chat| chat.state.select(Kind::Persona, Some("Nobody".to_owned()))).unwrap();
    assert_eq!(runtime.open_chat(&id).unwrap().state.selection(Kind::Persona), Some("User"));
    runtime.flush();
    assert!(memory.names().is_empty());
}

#[test]
fn a_rename_trims_saves_and_lists_the_name_and_a_blank_one_is_refused() {
    let runtime = scratch::runtime();
    let id = chat_of_three(&runtime);
    assert_eq!(runtime.rename_chat(&id, " Tea  time ").unwrap(), "Tea time");
    runtime.flush();
    assert_eq!(scratch::listed(&runtime, &id).unwrap().display_name, "Tea time");
    assert!(matches!(runtime.rename_chat(&id, " "), Err(Error::Chat(chat::Error::NameRequired))));
}

#[test]
fn a_branch_request_answers_with_the_turns_it_moved() {
    let runtime = scratch::runtime();
    let id = chat_of_three(&runtime);
    let [a, b, c] = ["a", "b", "c"].map(uuid);
    let events = runtime.stream_events();
    let request = runtime.start_branch(&id, Branching::Move(vec![a], 2));
    let moved = match next_event(&events) {
        StreamEvent::Answered { request: answered, answer: Answer::Branched(moved) } if answered == request => moved,
        event => panic!("not the move's answer: {event:?}"),
    };
    let originals: Vec<Uuid> = moved.copies.iter().map(|(original, _)| *original).collect();
    assert_eq!((moved.from, originals), (0, vec![b, c, a]));
    let copy = moved.copies[2].1.clone();
    assert_eq!((copy.index, &copy), (2, &turn_view(&runtime, &id, copy.id)));
}

#[test]
fn a_refused_branch_writes_nothing() {
    let runtime = scratch::runtime();
    let id = chat_of_three(&runtime);
    runtime.flush();
    let before = scratch::listed(&runtime, &id).unwrap();
    let error = runtime.branch(&id, &Branching::Delete(vec![Uuid::nil()])).unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::TurnNotFound)));
    runtime.flush();
    assert_eq!(scratch::listed(&runtime, &id).unwrap(), before);
}

#[test]
fn renaming_or_restarting_an_unknown_chat_is_refused() {
    let runtime = scratch::runtime();
    assert!(matches!(runtime.rename_chat("zz", "Tea"), Err(Error::ChatNotFound)), "neither open nor listed");
    let error = runtime.restart_chat("zz").unwrap_err();
    assert!(matches!(error, Error::ChatNotLoaded));
    assert_eq!(error.to_string(), "Chat not loaded.");
}

fn chat_of_three(runtime: &Runtime) -> String {
    let id = runtime.create_chat(false);
    runtime
        .with_chat(&id, |chat| {
            for turn_id in ["a", "b", "c"] {
                chat.register_turn(user_turn(turn_id, &[&format!("{turn_id}1")]));
            }
        })
        .unwrap();
    id
}

#[test]
fn switching_to_an_unknown_turn_or_in_an_unloaded_chat_is_refused() {
    let runtime = scratch::runtime();
    let id = chat_of_three(&runtime);
    let error = runtime.switch_leaf(&id, Some(&Spot::owned(Uuid::nil()))).unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::TurnNotFound)));
    assert!(matches!(runtime.switch_leaf("zz", None), Err(Error::ChatNotLoaded)));
}

#[test]
fn a_turn_a_copy_replaced_is_hidden_and_unhidden_through_its_copy() {
    let runtime = scratch::runtime();
    let id = chat_of_three(&runtime);
    let (a, c) = (uuid("a"), uuid("c"));
    runtime.branch(&id, &Branching::Delete(vec![a])).unwrap();
    let hidden = runtime.set_turns_hidden(&id, std::slice::from_ref(&c), true).unwrap();
    assert_eq!(hidden[0].was, Some(c), "a copy in the shared turn's place");
    let again = runtime.set_turns_hidden(&id, std::slice::from_ref(&c), true).unwrap();
    assert!(again.is_empty(), "the copy already hidden");
    let unhidden = runtime.set_turns_hidden(&id, std::slice::from_ref(&c), false).unwrap();
    assert!(!unhidden[0].hidden && unhidden[0].id == hidden[0].id && unhidden[0].was == Some(c));
}

#[test]
fn labeling_a_turn_answers_with_its_spot_and_refuses_a_blank_label() {
    let runtime = scratch::runtime();
    let id = chat_of_three(&runtime);
    let b = uuid("b");
    assert_eq!(runtime.label_turn(&id, &Spot::owned(b), "  start ").unwrap().spot, Spot::owned(b));
    runtime.label_turn(&id, &Spot::owned(b), " ").unwrap_err();
    runtime.clear_label(&id, &Spot::owned(b)).unwrap();
}

#[test]
fn forking_saves_the_turns_path_as_a_new_chat() {
    let runtime = scratch::runtime();
    let id = chat_of_three(&runtime);
    let b = uuid("b");
    let fork = runtime.fork_chat(&id, &Spot::owned(b)).unwrap();
    assert_eq!(saved(&runtime, &fork).state.leaf, Some(b));
    let transcript: Vec<Uuid> = runtime.chat_view(&fork).unwrap().turns.into_iter().map(|turn| turn.id).collect();
    assert_eq!(transcript, [uuid("a"), uuid("b")]);
    let entry = scratch::listed(&runtime, &fork).unwrap();
    assert_eq!((entry.meta.turn_count, entry.meta.last_message_excerpt.as_str()), (2, "b1 says hi"));
}

#[test]
fn a_fork_leaves_the_original_as_it_was() {
    let runtime = scratch::runtime();
    let id = chat_of_three(&runtime);
    let before = saved(&runtime, &id);
    runtime.fork_chat(&id, &Spot::owned(uuid("b"))).unwrap();
    assert_eq!(saved(&runtime, &id), before);
}

#[test]
fn a_refused_fork_makes_no_chat() {
    let runtime = scratch::runtime();
    let id = chat_of_three(&runtime);
    let before = runtime.list_chats().len();
    assert!(matches!(runtime.fork_chat(&id, &Spot::owned(Uuid::nil())), Err(Error::Chat(chat::Error::TurnNotFound))));
    assert_eq!(runtime.list_chats().len(), before);
}

#[test]
fn editing_a_message_formats_it() {
    let runtime = scratch::runtime();
    let id = runtime.create_chat(false);
    let [a, a1] = ["a", "a1"].map(uuid);
    runtime.with_chat(&id, |chat| chat.register_turn(user_turn("a", &["a1"]))).unwrap();
    let turn = runtime.edit_message(&id, a, a1, "  Hello.\n").unwrap();
    assert_eq!(turn, turn_view(&runtime, &id, a));
    assert_eq!(turn.active().unwrap().content.as_str(), "Hello.");
    let content = runtime.with_chat(&id, |chat| chat.find_message(a1).unwrap().content.to_string()).unwrap();
    assert_eq!(content, "Hello.");
    assert!(matches!(runtime.edit_message(&id, a, Uuid::nil(), "x"), Err(Error::Chat(chat::Error::MessageNotFound))));
    assert!(matches!(runtime.edit_message("zz", a, a1, "x"), Err(Error::ChatNotLoaded)));
}

#[test]
fn an_added_message_takes_its_role_and_the_formatting() {
    let runtime = scratch::runtime();
    let id = runtime.create_chat(false);
    let (config, state) = (runtime.config(), runtime.open_chat(&id).unwrap().state);
    let persona = state.speaker(&config, Kind::Persona);
    let cases = [
        (Role::User, "  Hello.\n", persona.clone(), "Hello.".to_owned()),
        (Role::Assistant, "{{user}} waves.", state.speaker(&config, Kind::Character), format!("{persona} waves.")),
        (Role::System, "Night falls.", "System".to_owned(), "Night falls.".to_owned()),
    ];
    for (role, text, participant, content) in cases {
        let turn = runtime.add_message(&id, role, text).unwrap();
        assert_eq!(turn, turn_view(&runtime, &id, turn.id));
        let message = turn.active().unwrap();
        assert_eq!(
            (message.role, message.participant.to_string(), message.content.to_string()),
            (role, participant, content)
        );
        let counted = message.current_tokens().content;
        assert!(message.reply.is_none() && counted.is_none(), "{role:?}: written, counted later");
    }
    runtime.with_chat(&id, |chat| chat.streaming = true).unwrap();
    let before = contents(&runtime.open_chat(&id).unwrap());
    let error = runtime.add_message(&id, Role::User, "More.").unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::StreamingInProgress)));
    assert_eq!(contents(&runtime.open_chat(&id).unwrap()), before, "refused, nothing changes");
}

fn turn_ops() -> (Runtime, String, Bundle) {
    let runtime = scratch::runtime();
    let id = runtime.create_chat(false);
    runtime
        .with_chat(&id, |chat| {
            chat.register_turn(user_turn("a", &["a1", "a2", "a3"]));
            chat.register_turn(Turn::new(Message::model(chat, &Config::default())));
        })
        .unwrap();
    runtime.rename_chat(&id, "Tea").unwrap();
    let saved = saved(&runtime, &id);
    (runtime, id, saved)
}

#[test]
fn a_swipe_returns_its_turn_as_it_now_stands() {
    let (runtime, id, _) = turn_ops();
    let a = uuid("a");
    let left = runtime.swipe_turn(&id, a, Direction::Left).unwrap();
    assert_eq!(left, turn_view(&runtime, &id, a));
    assert_eq!((left.active_message, runtime.open_chat(&id).unwrap().turns[0].active_message), (Some(2), Some(2)));
    let right = runtime.swipe_turn(&id, a, Direction::Right).unwrap();
    assert_eq!((right.active().unwrap().id, &right), (uuid("a1"), &turn_view(&runtime, &id, a)));
}

fn hidden_a(runtime: &Runtime, id: &str) -> (Uuid, Uuid) {
    let a = uuid("a");
    runtime.set_turns_hidden(id, std::slice::from_ref(&a), true).unwrap();
    (a, runtime.open_chat(id).unwrap().turns[1].id)
}

#[test]
fn hiding_returns_the_turns_it_changed_and_leaves_a_hidden_one_alone() {
    let (runtime, id, _) = turn_ops();
    let (a, b) = hidden_a(&runtime, &id);
    let before = runtime.open_chat(&id).unwrap().turns[0].clone();
    let hidden = runtime.set_turns_hidden(&id, &[a, b], true).unwrap();
    assert_eq!(hidden, [turn_view(&runtime, &id, b)]);
    assert!(hidden[0].hidden && runtime.open_chat(&id).unwrap().turns[0] == before);
}

#[test]
fn hiding_with_an_unknown_turn_changes_none() {
    let (runtime, id, _) = turn_ops();
    let (a, _) = hidden_a(&runtime, &id);
    let error = runtime.set_turns_hidden(&id, &[a, Uuid::nil()], false).unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::TurnNotFound)));
    assert!(runtime.open_chat(&id).unwrap().turns[0].hidden);
}

#[test]
fn unhiding_returns_every_turn_and_a_turn_listed_twice_is_set_once() {
    let (runtime, id, _) = turn_ops();
    let (a, b) = hidden_a(&runtime, &id);
    runtime.set_turns_hidden(&id, &[b], true).unwrap();
    assert_eq!(runtime.set_turns_hidden(&id, &[a, b], false).unwrap().len(), 2);
    let twice = runtime.set_turns_hidden(&id, &[a, a], true).unwrap();
    assert!(twice.len() == 1 && turn_view(&runtime, &id, a).hidden);
}

#[test]
fn turn_operations_leave_the_chat_for_the_writer() {
    let (runtime, id, saved_before) = turn_ops();
    let store = scratch::backing().store(&scratch::listed(&runtime, &id).unwrap().name);
    runtime.swipe_turn(&id, uuid("a"), Direction::Left).unwrap();
    hidden_a(&runtime, &id);
    assert_eq!(store.open().unwrap(), saved_before);
    assert!(runtime.open_chat(&id).unwrap().unsaved(), "left for the writer");
}

#[test]
fn a_swipe_of_an_unknown_turn_or_chat_is_refused() {
    let (runtime, id, _) = turn_ops();
    let error = runtime.swipe_turn(&id, Uuid::nil(), Direction::Left).unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::TurnNotFound)));
    assert!(matches!(runtime.swipe_turn("zz", uuid("a"), Direction::Right), Err(Error::ChatNotLoaded)));
}

#[test]
fn a_swipe_while_streaming_is_refused_and_changes_nothing() {
    let (runtime, id, _) = turn_ops();
    runtime.with_chat(&id, |chat| chat.streaming = true).unwrap();
    let before = contents(&runtime.open_chat(&id).unwrap());
    let error = runtime.swipe_turn(&id, uuid("a"), Direction::Right).unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::StreamingInProgress)));
    assert_eq!(error.to_string(), "Streaming in progress.");
    assert_eq!(contents(&runtime.open_chat(&id).unwrap()), before);
}

fn nyx_and_hoot() -> (Runtime, String) {
    let runtime = scratch::runtime();
    let values = serde_json::json!({"description": "Cat.", "greetings": ["Hi.", "Back?"]});
    runtime.save_library_object(Kind::Character, None, "Nyx", values.as_object().unwrap()).unwrap();
    let values = serde_json::json!({"description": "Owl.", "greetings": ["Hoo."]});
    runtime.save_library_object(Kind::Character, None, "Hoot", values.as_object().unwrap()).unwrap();
    let id = runtime.create_chat(false);
    (runtime, id)
}

fn character(name: &str) -> SettingsPatch {
    settings_patch!(character: Some(name.to_owned()))
}

#[test]
fn a_settings_patch_that_seeds_no_greeting_returns_no_change() {
    let (runtime, id) = nyx_and_hoot();
    let persona = settings_patch!(persona: Some("User".to_owned()));
    assert_eq!(runtime.update_chat_settings(&id, &persona).unwrap(), GreetingChange::default());
    runtime.update_chat_settings(&id, &character("Nyx")).unwrap();
    assert_eq!(runtime.update_chat_settings(&id, &character("Nyx")).unwrap(), GreetingChange::default(), "the same");
}

#[test]
fn a_characters_greetings_seed_an_empty_chat_and_come_back_as_the_turn_seeded() {
    let (runtime, id) = nyx_and_hoot();
    let seeded = runtime.update_chat_settings(&id, &character("Nyx")).unwrap();
    assert_eq!(seeded.removed, None);
    let seeded = seeded.seeded.unwrap();
    let turn_id = runtime.open_chat(&id).unwrap().turns[0].id;
    assert_eq!(seeded, turn_view(&runtime, &id, turn_id));
    assert_eq!((seeded.index, seeded.message_count(), seeded.active().unwrap().content.as_str()), (0, 2, "Hi."));
}

#[test]
fn another_character_swaps_the_greeting_turn() {
    let (runtime, id) = nyx_and_hoot();
    let first = runtime.update_chat_settings(&id, &character("Nyx")).unwrap().seeded.unwrap().id;
    let change = runtime.update_chat_settings(&id, &character("Hoot")).unwrap();
    assert_eq!(change.removed, Some(first));
    assert_eq!(change.seeded.unwrap().active().unwrap().content.as_str(), "Hoo.");
}

#[test]
fn a_persona_switch_reseeds_an_untouched_greeting_and_a_rename_or_deletion_does_not() {
    let (runtime, id) = nyx_and_hoot();
    let first = runtime.update_chat_settings(&id, &character("Nyx")).unwrap().seeded.unwrap().id;
    runtime.save_library_object(Kind::Persona, None, "Ada", &serde_json::Map::new()).unwrap();
    let change = runtime.update_chat_settings(&id, &settings_patch!(persona: Some("Ada".to_owned()))).unwrap();
    assert_eq!(change.removed, Some(first));
    let seeded = change.seeded.unwrap();
    runtime.rename_preset(Kind::Persona, "Ada", "Ida").unwrap();
    runtime.delete_preset(Kind::Persona, "Ida").unwrap();
    assert_eq!(runtime.open_chat(&id).unwrap().turns[..], [Arc::clone(&seeded.turn)]);
}

#[test]
fn a_character_without_greetings_takes_the_greeting_turn_away() {
    let (runtime, id) = nyx_and_hoot();
    let first = runtime.update_chat_settings(&id, &character("Nyx")).unwrap().seeded.unwrap().id;
    let change = runtime.update_chat_settings(&id, &character("Assistant")).unwrap();
    assert_eq!((change.removed, change.seeded), (Some(first), None));
    assert!(runtime.open_chat(&id).unwrap().turns.is_empty());
}

#[test]
fn a_message_sent_as_the_character_alone_stays_through_a_switch() {
    let (runtime, id) = nyx_and_hoot();
    let said = runtime.add_message(&id, Role::Assistant, "Hi.").unwrap();
    runtime.save_library_object(Kind::Persona, None, "Bea", &serde_json::Map::new()).unwrap();
    for patch in [character("Hoot"), settings_patch!(persona: Some("Bea".to_owned()))] {
        assert_eq!(runtime.update_chat_settings(&id, &patch).unwrap(), GreetingChange::default(), "{patch:?}");
    }
    assert_eq!(runtime.open_chat(&id).unwrap().turns[..], [said.turn]);
}

fn connect(runtime: &Runtime, id: &str) {
    let patch = settings_patch!(connection_provider: Patch::Set(koboldcpp::KEY));
    runtime.update_chat_settings(id, &patch).unwrap();
}

pub(crate) fn record_reply(runtime: &Runtime, id: &str, content: &str) -> Uuid {
    let config = runtime.config();
    let chat = runtime.open_chat(id).unwrap();
    let snapshot = estimated(&chat, &config, &NoCounts);
    let message_id = add_model_turn(runtime, id, content);
    runtime.with_chat(id, |chat| chat.keep_snapshot(message_id, snapshot)).unwrap();
    message_id
}

fn record_evicting_reply(runtime: &Runtime, id: &str, evicted: usize, strategy: EvictionStrategy) {
    let chat = runtime.open_chat(id).unwrap();
    let mut snapshot = full_snapshot(&chat, &runtime.config(), GenerationType::Send, None);
    let plan = &mut snapshot.plan;
    let history: Vec<usize> =
        (0..plan.candidates.len()).filter(|&at| plan.candidates[at].kind == CandidateKind::ChatMessage).collect();
    plan.selected.retain(|at| !history[..evicted].contains(at));
    plan.rejected = vec![EvictionRun { count: evicted, strategy, ..EvictionRun::default() }];
    let message_id = add_model_turn(runtime, id, "Reply.");
    runtime.with_chat(id, |chat| chat.keep_snapshot(message_id, snapshot)).unwrap();
}

fn said_turns(runtime: &Runtime, id: &str, count: usize) -> Vec<Uuid> {
    connect(runtime, id);
    for n in 0..count {
        add_user_turn(runtime, id, &format!("Message {n}."));
    }
    runtime.with_chat(id, |chat| chat.path().iter().map(|turn| turn.id).collect()).unwrap()
}

#[test]
fn the_context_marker_names_the_oldest_message_the_prompt_held_in_memory_kept() {
    let runtime = scratch::runtime();
    let id = runtime.create_chat(false);
    let turns = said_turns(&runtime, &id, 4);
    assert_eq!(runtime.context_marker(&id), None, "no reply yet");
    record_evicting_reply(&runtime, &id, 2, EvictionStrategy::OldestFirst);
    assert_eq!(runtime.context_marker(&id), Some(turns[2]));
}

#[test]
fn a_reopened_chats_context_marker_waits_for_its_record_and_reads_it() {
    let runtime = scratch::runtime();
    let id = runtime.create_chat(false);
    let turns = said_turns(&runtime, &id, 4);
    record_evicting_reply(&runtime, &id, 2, EvictionStrategy::OldestFirst);
    scratch::saved(&runtime, &id);
    runtime.close_chat(&id).unwrap();
    let refreshed = runtime.stream_events();
    runtime.open_chat(&id).unwrap();
    wait_refreshed(&refreshed, &id);
    assert_eq!(runtime.context_marker(&id), None, "while its record is read");
    wait_refreshed(&refreshed, &id);
    assert_eq!(runtime.context_marker(&id), Some(turns[2]), "from its record");
}

#[test]
fn a_prompt_that_evicted_example_messages_alone_sets_no_context_marker() {
    let runtime = scratch::runtime();
    let id = runtime.create_chat(false);
    said_turns(&runtime, &id, 4);
    record_evicting_reply(&runtime, &id, 1, EvictionStrategy::BeforeAnyChatMessage);
    assert_eq!(runtime.context_marker(&id), None);
}

#[test]
fn a_temporary_chats_context_marker_reads_its_prompt_in_memory_until_an_unrecorded_reply() {
    let runtime = scratch::runtime();
    let scratch = runtime.create_chat(true);
    let turns = said_turns(&runtime, &scratch, 3);
    record_evicting_reply(&runtime, &scratch, 1, EvictionStrategy::OldestFirst);
    assert_eq!(runtime.context_marker(&scratch), Some(turns[1]));
    add_model_turn(&runtime, &scratch, "Unrecorded.");
    assert_eq!(runtime.context_marker(&scratch), None, "a latest reply with no record");
}

#[test]
fn the_context_marker_keeps_to_its_message_through_an_edit_and_a_move_hides_it() {
    let runtime = scratch::runtime();
    let id = runtime.create_chat(false);
    let turns = said_turns(&runtime, &id, 4);
    record_evicting_reply(&runtime, &id, 2, EvictionStrategy::OldestFirst);
    runtime.branch(&id, &Branching::Delete(vec![turns[0]])).unwrap();
    assert_eq!(runtime.context_marker(&id), Some(turns[2]), "shared into the branch the delete made");
    let said = runtime.with_chat(&id, |chat| chat.find_turn(turns[2]).unwrap().alternates[0].id).unwrap();
    let edited = runtime.edit_message(&id, turns[2], said, "Edited.").unwrap().id;
    assert_ne!(edited, turns[2], "the edit copied the shared turn");
    assert_eq!(runtime.context_marker(&id), Some(edited), "on the copy the edit made");
    let reply = runtime.with_chat(&id, |chat| chat.tail_turn().unwrap().id).unwrap();
    runtime.branch(&id, &Branching::Move(vec![reply], 2)).unwrap();
    assert_eq!(runtime.context_marker(&id), Some(edited), "a move below it copies the reply, not its message");
    runtime.branch(&id, &Branching::Move(vec![turns[1]], 1)).unwrap();
    assert_eq!(runtime.context_marker(&id), None, "gone with the copies a move of it made");
}

fn recorded_twice() -> (Runtime, String, String, Uuid) {
    let runtime = scratch::runtime();
    let id = runtime.create_chat(false);
    connect(&runtime, &id);
    add_user_turn(&runtime, &id, "Begin.");
    record_reply(&runtime, &id, "Very well.");
    add_user_turn(&runtime, &id, "Continue.");
    let second = record_reply(&runtime, &id, "As you wish.");
    let name = scratch::saved(&runtime, &id);
    (runtime, id, name, second)
}

#[test]
fn a_written_chat_closes_at_once() {
    let (runtime, id, _, _) = recorded_twice();
    assert!(!runtime.close_chat(&id).unwrap());
}

fn swept() -> (Runtime, String, String, Uuid) {
    let (runtime, id, name, second) = recorded_twice();
    runtime.close_chat(&id).unwrap();
    sql(&scratch::backing(), &name, "INSERT INTO record (data) VALUES (?1)", [r#"{"version":0,"items":[]}"#]);
    runtime.open_chat(&id).unwrap();
    add_user_turn(&runtime, &id, "Onward.");
    (runtime, id, name, second)
}

#[test]
fn closing_a_chat_sweeps_its_context_records_once_the_writer_has_it() {
    let (runtime, id, name, _) = swept();
    assert!(runtime.close_chat(&id).unwrap(), "the new turn is left to the writer");
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)));
    runtime.flush();
    assert_eq!(scalar(&scratch::backing(), &name, "SELECT count(*) FROM record"), 2);
}

#[test]
fn a_swept_chat_keeps_the_records_its_replies_name() {
    let (runtime, id, _, second) = swept();
    runtime.close_chat(&id).unwrap();
    runtime.flush();
    runtime.open_chat(&id).unwrap();
    let itemization = runtime.read_message_itemization(&id, second).unwrap();
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let items = itemization.prompt.unwrap().items;
    let contents: Vec<&str> = items.iter().map(|item| item.candidate.content.as_str()).collect();
    assert!(contents.ends_with(&["Begin.", "Very well.", "Continue."]));
}

#[test]
fn the_context_gc_task_sweeps_the_records_of_open_chats() {
    let runtime = scratch::runtime();
    let id = runtime.create_chat(false);
    connect(&runtime, &id);
    add_user_turn(&runtime, &id, "Begin.");
    let reply = record_reply(&runtime, &id, "Very well.");
    scratch::saved(&runtime, &id);
    let chat = runtime.open_chat(&id).unwrap();
    let again = full_snapshot(&chat, &runtime.config(), GenerationType::Swipe, None);
    runtime.with_chat(&id, |chat| chat.keep_snapshot(reply, again)).unwrap();
    let name = scratch::saved(&runtime, &id);
    let records = || scalar(&scratch::backing(), &name, "SELECT count(*) FROM record");
    assert_eq!(records(), 2, "a reply recorded again leaves its old record");
    runtime.run_tasks(runtime.with_chat(&id, |chat| chat.source.instant()).unwrap());
    assert_eq!(records(), 1, "one pass sweeps the old record");
}

#[test]
fn a_failed_sweep_is_logged_once() {
    let runtime = scratch::runtime();
    let id = runtime.create_chat(false);
    runtime.with_chat(&id, Chat::mark_modified).unwrap();
    let name = scratch::saved(&runtime, &id);
    scratch::backing().fail(Name::Chat(&name), Some("file is not a database"));
    let mark = logs::mark();
    let now = runtime.with_chat(&id, |chat| chat.source.instant()).unwrap();
    runtime.run_tasks(now);
    runtime.run_tasks(now + Duration::from_secs(3600));
    let reports = logs::reports_since(mark, &id);
    assert_eq!(reports.len(), 1, "{reports:?}");
    let failure = format!("ERROR ashyo::runtime::writer Could not sweep the context store of chat {id}: ");
    assert!(reports[0].starts_with(&failure), "{}", reports[0]);
}

fn temporary() -> (Memory, Runtime, String) {
    let (memory, runtime) = scratch::prepared();
    let id = runtime.create_chat(true);
    connect(&runtime, &id);
    add_user_turn(&runtime, &id, "Hello.");
    let reply = record_reply(&runtime, &id, "Nothing persists.");
    runtime.rename_chat(&id, "Other").unwrap();
    let turn = runtime.open_chat(&id).unwrap().tail_turn().unwrap().id;
    runtime.edit_message(&id, turn, reply, "Still nothing.").unwrap();
    let first = runtime.open_chat(&id).unwrap().turns[0].id;
    let moved = runtime.branch(&id, &Branching::Move(vec![first], 1)).unwrap();
    runtime.branch(&id, &Branching::Delete(vec![moved.copies[1].1.id])).unwrap();
    (memory, runtime, id)
}

#[test]
fn a_temporary_chat_takes_every_change_in_memory() {
    let (_, runtime, id) = temporary();
    assert_eq!(runtime.open_chat(&id).unwrap().name.as_deref(), Some("Other"));
}

#[test]
fn a_temporary_chat_is_never_saved_open_or_closed() {
    let (memory, runtime, id) = temporary();
    runtime.flush();
    assert!(memory.names().is_empty(), "open");
    assert!(!runtime.close_chat(&id).unwrap());
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)));
    runtime.flush();
    assert!(memory.names().is_empty() && scratch::listed(&runtime, &id).is_none(), "closed");
}

#[test]
fn an_invalid_ui_value_is_refused_at_its_path_and_kept_out() {
    let (memory, runtime) = scratch::prepared();
    let cases = [
        (json!({"show_message_indices": false, "color_scheme": "red"}), "config.ui.color_scheme"),
        (json!({"show_message_indices": false, "message_font_size": "large"}), "config.ui.message_font_size"),
    ];
    for (change, path) in cases {
        let (Error::Config(error) | Error::InvalidValue { source: error, .. }) =
            runtime.update_ui(&map(change)).unwrap_err()
        else {
            panic!("a config error");
        };
        assert_eq!(error.path(), Some(path));
        assert_eq!(runtime.config().to_value(), Config::default().to_value());
        assert!(!memory.exists(Name::Config));
    }
}

#[test]
fn a_ui_update_whose_config_cannot_be_written_is_not_kept() {
    let (memory, runtime) = scratch::prepared();
    memory.fail(Name::Config, Some("blocked"));
    let error = runtime.update_ui(&map(json!({"show_message_indices": false}))).unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error}");
    assert_eq!(runtime.config().to_value(), Config::default().to_value());
    assert!(!memory.exists(Name::Config));
}

#[test]
fn a_saved_ui_update_is_kept() {
    let (memory, runtime) = scratch::prepared();
    runtime.update_ui(&map(json!({"color_scheme": "rose_mist", "show_message_indices": false}))).unwrap();
    let mut expected = Config::default();
    expected.ui.color_scheme = ColorScheme::RoseMist;
    expected.ui.show_message_indices = false;
    assert_eq!(runtime.config().to_value(), expected.to_value());
    assert_eq!(Config::load(&memory).unwrap(), expected);
}

fn next_event(events: &mpsc::Receiver<StreamEvent>) -> StreamEvent {
    events.recv_timeout(Duration::from_secs(10)).expect("an event arrives")
}

#[test]
fn opening_a_chat_returns_before_its_connection_answers() {
    let routes = Routes::default();
    let runtime = scratch::prepare_on(&Memory::default(), &routes);
    let (gate, (arrive, arrivals)) = (Gate::default(), mpsc::channel());
    let held = gate.clone();
    routes.route("127.0.0.1:5001", move |_, _| {
        let _ = arrive.send(());
        held.wait();
        (200, r#"{"value":13312}"#.to_owned())
    });
    let id = runtime.create_chat(false);
    let patch = settings_patch!(
        connection_provider: Patch::Set(koboldcpp::KEY),
        connection_overrides: map(json!({"address": "127.0.0.1", "port": 5001})),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    runtime.close_chat(&id).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    let events = runtime.stream_events();
    let chat = runtime.open_chat(&id).unwrap();
    arrivals.recv_timeout(Duration::from_secs(10)).expect("a request arrives");
    let config = runtime.config();
    let size = chat.state.setting(&config, Kind::Connection, "context_size");
    assert_eq!(size.unwrap().value, Value::Null, "opened with nothing learned");
    gate.open();
    assert!(matches!(
        next_event(&events),
        StreamEvent::Refreshed { chat_id } if chat_id == id
    ));
    let learned = runtime.with_chat(&id, |chat| chat.state.setting(&config, Kind::Connection, "context_size"));
    assert_eq!(learned.unwrap().unwrap().value, json!(13312));
}

#[test]
fn a_panicking_worker_is_logged_and_the_runtime_goes_on() {
    let runtime = scratch::runtime();
    let events = runtime.stream_events();
    let mark = logs::mark();
    let panicked = runtime.start_request("listing", |_| panic!("a worker panicked on purpose"));
    match next_event(&events) {
        StreamEvent::Refused { request, error } => {
            assert_eq!(request, panicked);
            assert_eq!(error.to_string(), "The listing panicked.", "a failed answer");
        }
        event => panic!("not a refusal: {event:?}"),
    }
    let entry = "[ashyo worker listing] panicked: a worker panicked on purpose";
    let line = (logs::lines_since(mark).into_iter()).find(|line| line.contains(entry)).expect("the panic is logged");
    assert!(line.starts_with("ERROR "), "{line}");
    let request = runtime.start_request("after", |_| Ok(Answer::ConnectionTested));
    assert!(matches!(
        next_event(&events),
        StreamEvent::Answered { request: answered, answer: Answer::ConnectionTested }
            if answered == request
    ));
    let id = runtime.create_chat(false);
    assert!(runtime.with_chat(&id, |_| ()).is_ok(), "the runtime's lock is taken still");
}

#[test]
fn a_chat_s_status_reuses_a_passed_settings_check_until_they_or_the_auth_file_s_stamp_change() {
    let (memory, runtime) = scratch::prepared();
    let id = runtime.create_chat(false);
    stage_stub_account(&runtime);
    let connection = map(json!({"model": "m", "account": "Stub"}));
    let patch = settings_patch!(connection_provider: Patch::Set(openrouter::KEY), connection_overrides: connection);
    runtime.update_chat_settings(&id, &patch).unwrap();
    let status = runtime.chat_status(&id).unwrap();
    runtime.wait_idle();
    let reads = || memory.reads(Name::Credentials);
    let read = reads();
    assert_eq!((runtime.chat_status(&id).unwrap(), reads()), (status, read), "unread while its stamp stands");
    runtime.update_chat_settings(&id, &chat::SettingsPatch::default()).unwrap();
    let read = reads();
    runtime.chat_status(&id).unwrap();
    assert!(reads() > read, "read again once the settings change");
    memory.write(Name::Credentials, "x").unwrap();
    let (built, error) = (runtime.chat_settings(&id).unwrap_err(), runtime.chat_status(&id).unwrap_err());
    assert_eq!((error.to_string(), error.is_refusal()), (built.to_string(), built.is_refusal()), "as the build");
    let read = reads();
    runtime.chat_status(&id).unwrap_err();
    assert!(reads() > read, "a failure checked again whatever the stamp");
}

fn named(runtime: &Runtime, id: &str) -> Option<String> {
    runtime.chat_status(id).unwrap();
    runtime.wait_idle();
    runtime.chat_status(id).unwrap().name
}

#[test]
fn an_openrouter_chat_is_named_as_listed_an_alias_by_its_own_name_and_an_unlisted_model_not_at_all() {
    let routes = Routes::default();
    let models = staging::fixture("openrouter/models-tilde-alias.json");
    routes.route("openrouter.ai", move |_, _| (200, models.clone()));
    let runtime = scratch::prepare_on(&Memory::default(), &routes);
    stage_stub_account(&runtime);
    let name = |model| named(&runtime, &openrouter_chat(&runtime, model, None, json!({"account": STUB_ACCOUNT})));
    let names = ["moonshotai/kimi-k3", "~z-ai/glm-latest", "~moonshotai/kimi-latest", "test/absent"].map(name);
    assert_eq!(names.each_ref().map(Option::as_deref), [Some("Kimi K3"), Some("GLM Latest"), None, None]);
}

#[test]
fn an_openai_compatible_or_llamacpp_chat_is_named_by_its_model_setting_at_once_with_no_server() {
    let runtime = scratch::runtime();
    let chats = [compatible_chat(&runtime, json!({"model": "m"})), llamacpp_chat(&runtime, json!({"model": "x.gguf"}))];
    let names = chats.map(|id| runtime.chat_status(&id).unwrap().name);
    assert_eq!(names.each_ref().map(Option::as_deref), [Some("m"), Some("x.gguf")]);
}

type Routed = (Runtime, String, Gate, http::Requests, mpsc::Receiver<()>);

fn routed_chat(held: usize, failed: usize) -> Routed {
    let (routes, gate, asked, (arrive, arrived)) =
        (Routes::default(), Gate::default(), AtomicUsize::new(0), mpsc::channel());
    let (hold, models) = (gate.clone(), json!({"data": [{"id": "a", "name": "A"}, {"id": "b", "name": "B"}]}));
    let requests = routes.route("openrouter.ai", move |_, _| {
        let at = asked.fetch_add(1, Ordering::SeqCst);
        if at == held {
            let _ = arrive.send(());
            hold.wait();
        }
        (if at == failed { 500 } else { 200 }, models.to_string())
    });
    let runtime = scratch::prepare_on(&Memory::default(), &routes);
    stage_stub_account(&runtime);
    let id = openrouter_chat(&runtime, "a", None, json!({"account": STUB_ACCOUNT, "context_size": 8192}));
    (runtime, id, gate, requests, arrived)
}

fn edit_preset(runtime: &Runtime, id: &str) -> Option<String> {
    runtime.save_library_object(Kind::Connection, Some("Router"), "Router", &map(json!({"model": "b"}))).unwrap();
    runtime.chat_status(id).unwrap().name
}

#[test]
fn a_change_the_name_depends_on_clears_it_at_once_from_the_chat_or_its_preset_and_others_keep_it_unasked() {
    let (runtime, id, gate, requests, _) = routed_chat(1, usize::MAX);
    let first = named(&runtime, &id);
    runtime.save_preset_as(&id, Kind::Connection, "Router").unwrap();
    runtime.update_chat_settings(&id, &settings_patch!(sampler_overrides: map(json!({"temperature": 0.5})))).unwrap();
    runtime.start_connection_metadata_refresh(&id);
    let kept = runtime.chat_status(&id).unwrap().name;
    let cleared = edit_preset(&runtime, &id);
    gate.open();
    let renamed = named(&runtime, &id);
    set_connection(&runtime, &id, json!({"model": "a"}));
    let names = [first, kept, cleared, renamed, named(&runtime, &id)];
    assert_eq!(names.each_ref().map(Option::as_deref), [Some("A"), Some("A"), None, Some("B"), Some("A")]);
    assert_eq!(http::received(&requests).len(), 3, "asked once for each change of model");
}

#[test]
fn a_name_answered_after_its_preset_was_edited_is_dropped_for_the_edits_own() {
    let (runtime, id, gate, requests, arrived) = routed_chat(0, usize::MAX);
    runtime.save_preset_as(&id, Kind::Connection, "Router").unwrap();
    let events = runtime.stream_events();
    runtime.chat_status(&id).unwrap();
    arrived.recv_timeout(Duration::from_secs(10)).expect("the first name request arrives");
    edit_preset(&runtime, &id);
    wait_refreshed(&events, &id);
    gate.open();
    runtime.wait_idle();
    let name = runtime.chat_status(&id).unwrap().name;
    assert_eq!((name.as_deref(), http::received(&requests).len()), (Some("B"), 2));
}

#[test]
fn a_failed_name_request_is_asked_again_by_the_next_connection_refresh_and_not_by_a_status_read() {
    let (runtime, id, _, requests, _) = routed_chat(usize::MAX, 0);
    let failed = named(&runtime, &id);
    runtime.wait_idle();
    let asked = http::received(&requests).len();
    runtime.start_connection_metadata_refresh(&id);
    let name = named(&runtime, &id);
    assert_eq!((failed, asked, name.as_deref()), (None, 1, Some("A")));
}
