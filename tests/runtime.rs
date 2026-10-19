use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use ashyo::chat::{
    self, Bundle, Chat, HumanMessage, Message, Meta, ModelMessage, Participants, Role, Spot, Store, Turn,
};
use ashyo::config::{ColorScheme, Config, Kind};
use ashyo::context::{EvictionRun, EvictionStrategy, ItemizationStatus, RequestType};
use ashyo::prompt::CandidateKind;
use ashyo::provider::{koboldcpp, openrouter};
use ashyo::runtime::{
    Answer, Branching, Direction, Error, HISTORY_LIMIT, History, HistoryEntry, Paths, Runtime, StreamEvent,
};
use ashyo::settings_patch;
use ashyo::transcript::{Format, Include};
use ashyo::view::GreetingChange;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::bundle;
use crate::estimate;
use crate::json;
use crate::logs;
use crate::scratch;
use crate::staging;

use bundle::{participant, participants_state, sorted, ts, user_turn, uuid, uuids, write};
use estimate::full_snapshot;
use json::map;
use staging::{add_model_turn, add_user_turn, stage_stub_account};

fn bundle(id: &str, name: Option<&str>) -> Bundle {
    Bundle {
        meta: Meta {
            id: id.to_owned(),
            name: name.map(str::to_owned),
            time_created: ts("2026-08-02T10:00:00.000000Z"),
            time_modified: None,
            time_saved: None,
            duration: 0,
            turn_count: 0,
            last_message_excerpt: String::new(),
            persona: "Ada".to_owned(),
            personas: Vec::new(),
            character: "Aria".to_owned(),
            characters: Vec::new(),
        },
        state: participants_state("Ada", "Aria"),
        turns: Vec::new(),
        draft: String::new(),
    }
}

fn bundle_with_times(id: &str, time_modified: Option<&str>, time_saved: Option<&str>) -> Bundle {
    let mut bundle = bundle(id, None);
    bundle.meta.time_modified = time_modified.map(ts);
    bundle.meta.time_saved = time_saved.map(ts);
    bundle
}

fn openable(mut bundle: Bundle) -> Bundle {
    bundle.state.participants = Participants { persona: participant("User"), character: participant("Assistant") };
    bundle.meta.persona = "User".to_owned();
    bundle.meta.character = "Assistant".to_owned();
    bundle
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path).unwrap().len()
}

fn files(paths: &Paths) -> Vec<PathBuf> {
    fs::read_dir(&paths.chats_dir).unwrap().map(|entry| entry.unwrap().path()).collect()
}

fn run_loop(runtime: &Arc<Runtime>) -> thread::JoinHandle<()> {
    let runtime = Arc::clone(runtime);
    thread::spawn(move || runtime.run())
}

fn wait_until(failure: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "{failure}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn prepare_creates_the_directories_and_loads_defaults() {
    let (paths, runtime) = scratch::prepared("prepare");
    assert!(paths.config_file.parent().unwrap().is_dir());
    assert!(paths.chats_dir.parent().unwrap().is_dir());
    assert!(paths.chats_dir.is_dir());
    assert!(!paths.config_file.exists());
    assert_eq!(runtime.config(), Config::default());
    assert!(runtime.list_chats().is_empty());
    assert!(runtime.first_run(), "no config file");
}

#[test]
fn a_second_runtime_on_the_same_folders_is_refused_until_the_first_is_dropped() {
    let (paths, runtime) = scratch::prepared("one-copy");
    let Err(error) = Runtime::prepare_sharing(paths.clone(), Arc::clone(scratch::vocabularies())) else {
        panic!("a second runtime shared the folders")
    };
    assert!(matches!(error, Error::AlreadyRunning), "{error}");
    assert_eq!(error.to_string(), "Another copy of Ashyo is already running.");
    drop(runtime);
    drop(scratch::prepare(paths.clone()));
    scratch::prepare(Paths { config_file: paths.data_dir().join("ashyo.json"), ..paths });
}

#[test]
fn prepare_fails_on_an_invalid_config() {
    let paths = scratch::paths("invalid-config");
    fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
    fs::write(&paths.config_file, "{").unwrap();
    assert!(Runtime::prepare(paths).is_err());
}

#[test]
fn the_catalog_holds_every_readable_chat_and_skips_the_rest() {
    let paths = scratch::paths("catalog");
    let unnamed = uuid("unnamed").to_string();
    write(&paths, &bundle(&unnamed, None));
    let at_version = |name: &str, version: i64| {
        let path = paths.chats_dir.join(name);
        rusqlite::Connection::open(&path).unwrap().pragma_update(None, "user_version", version).unwrap();
        path
    };
    let (newer, unversioned) = (at_version("newer.db", 5), at_version("unversioned.db", 0));
    let newer_bytes = fs::read(&newer).unwrap();
    fs::write(paths.chats_dir.join("broken.db"), "not a database, though long enough to have a header").unwrap();
    let mut coffee = Chat::new(Some("Coffee".to_owned()));
    let coffee_path = paths.chats_dir.join("coffee.db");
    coffee.save(&Store::new(&coffee_path)).unwrap();
    let damaged = uuid("damaged").to_string();
    write(&paths, &bundle(&damaged, None));
    let damaged_path = paths.chats_dir.join(format!("{damaged}.db"));
    let capitals = "UPDATE chat SET state = json_set(state, '$.leaf', ?1)";
    let leaf = uuid("leaf").to_string().to_uppercase();
    rusqlite::Connection::open(&damaged_path).unwrap().execute(capitals, [leaf]).unwrap();
    let damaged_bytes = fs::read(&damaged_path).unwrap();

    let mark = logs::mark();
    let runtime = scratch::prepare(paths.clone());
    for (path, version) in [(&newer, 5), (&unversioned, 0)] {
        let name = path.file_name().unwrap().to_str().unwrap();
        let skipped = format!(
            "Skipped chat {name}: chat {} has format version {version}, not the 4 this app reads",
            path.display()
        );
        assert_eq!(logs::reports_since(mark, &skipped), [format!("WARN ashyo::runtime::catalog {skipped}")]);
    }
    assert_eq!(logs::reports_since(mark, "Skipped chat broken.db: chat database").len(), 1);
    let skipped = logs::reports_since(mark, &format!("Skipped chat {damaged}.db: "));
    let named = |report: &String| report.ends_with("invalid value for chat field at state.leaf");
    assert!(matches!(&skipped[..], [report] if named(report)), "a leaf in capitals: {skipped:?}");
    assert_eq!(fs::read(&damaged_path).unwrap(), damaged_bytes, "a chat with a damaged leaf is left as it is");
    assert_eq!(fs::read(&newer).unwrap(), newer_bytes, "a newer chat is left untouched");
    let mut ids: Vec<String> = runtime.list_chats().into_iter().map(|entry| entry.meta.id).collect();
    ids.sort_unstable();
    assert_eq!(ids, sorted(vec![unnamed.clone(), coffee.id.clone()]));
    let entry = scratch::listed(&runtime, &coffee.id).unwrap();
    assert_eq!((entry.display_name.as_str(), &entry.path), ("Coffee", &coffee_path));
    assert_eq!((entry.meta, entry.file_size), (coffee.meta(), file_len(&coffee_path)));
    let entry = scratch::listed(&runtime, &unnamed).unwrap();
    assert_eq!(entry.meta, bundle(&unnamed, None).meta);
    assert_eq!(entry.display_name, "Ada / Aria", "unnamed, the persona and character");
}

#[test]
fn a_chat_converted_to_another_format_version_is_refused_by_an_open_an_export_and_both_renames() {
    let (paths, runtime) = scratch::prepared("other-version");
    runtime.save_library_object(Kind::Persona, None, "Ada", &serde_json::Map::new()).unwrap();
    let id = runtime.create_chat(Some("Tea".to_owned()));
    runtime.update_chat_settings(&id, &settings_patch!(persona: Some("Ada".to_owned()))).unwrap();
    runtime.close_chat(&id).unwrap();
    let path = scratch::saved(&runtime, &id);
    rusqlite::Connection::open(&path).unwrap().pragma_update(None, "user_version", 3).unwrap();
    let refused = format!("chat {} has format version 3, not the 4 this app reads", path.display());
    let opened = runtime.open_chat(&id).map(|chat| chat.id);
    assert!(matches!(&opened, Err(error) if error.to_string() == refused), "{opened:?}");
    let export = paths.data_dir().join("Tea.txt");
    let exported = runtime.export_transcript(&id, "Tea", Format::PlainText, Include::default(), &export);
    assert!(matches!(&exported, Err(error) if error.to_string() == refused), "{exported:?}");
    assert!(!export.exists());
    let renamed = runtime.rename_chat(&id, "Coffee");
    assert!(matches!(&renamed, Err(error) if error.to_string() == refused), "{renamed:?}");
    runtime.rename_preset(Kind::Persona, "Ada", "Eve").unwrap();
    let failures = runtime.flush();
    assert!(matches!(&failures[..], [failure] if failure.ends_with(&refused)), "{failures:?}");
}

#[test]
fn the_writer_saves_only_changed_chats() {
    let paths = scratch::paths("snapshot");
    let (modified_id, unmodified_id) = (uuid("modified").to_string(), uuid("unmodified").to_string());
    let modified = openable(bundle_with_times(
        &modified_id,
        Some("2026-08-02T10:05:00.000000Z"),
        Some("2026-08-02T10:04:00.000000Z"),
    ));
    let unmodified = openable(bundle_with_times(
        &unmodified_id,
        Some("2026-08-02T10:05:00.000000Z"),
        Some("2026-08-02T10:05:00.000000Z"),
    ));
    write(&paths, &modified);
    write(&paths, &unmodified);

    let runtime = Arc::new(scratch::prepare(paths.clone()));
    runtime.open_chat(&modified_id).unwrap();
    runtime.open_chat(&unmodified_id).unwrap();
    let before = scratch::listed(&runtime, &unmodified_id).unwrap();
    let unmodified_bytes = fs::read(&before.path).unwrap();
    let never_saved = runtime.create_chat(None);
    runtime.with_chat(&never_saved, Chat::mark_modified).unwrap();
    let untouched = runtime.create_chat(None);
    let looping = run_loop(&runtime);
    wait_until("the writer never ran", || {
        scratch::listed(&runtime, &never_saved).is_some()
            && scratch::listed(&runtime, &modified_id).unwrap().meta.time_saved != modified.meta.time_saved
    });
    runtime.stop();
    looping.join().unwrap();

    for id in [modified_id.as_str(), never_saved.as_str()] {
        let chat = runtime.open_chat(id).unwrap();
        let saved = Store::new(scratch::listed(&runtime, id).unwrap().path).open().unwrap();
        assert!(saved.meta.time_saved.unwrap() > chat.time_modified.unwrap());
        assert_eq!(saved, chat.to_bundle());
        assert_eq!(scratch::listed(&runtime, id).unwrap().meta, saved.meta);
    }
    assert_eq!(fs::read(&before.path).unwrap(), unmodified_bytes);
    assert_eq!(scratch::listed(&runtime, &unmodified_id).unwrap(), before);
    assert!(scratch::listed(&runtime, &untouched).is_none());
}

#[test]
fn stopping_ends_the_loop_promptly_or_before_it_runs() {
    let runtime = Arc::new(scratch::runtime("stop"));
    let looping = run_loop(&runtime);
    thread::sleep(Duration::from_millis(250));
    let stopped_at = Instant::now();
    assert!(runtime.stop());
    looping.join().unwrap();
    assert!(stopped_at.elapsed() < Duration::from_secs(1));
    assert!(!runtime.stop());
    let runtime = scratch::runtime("stop-first");
    assert!(runtime.stop());
    runtime.run();
    assert!(!runtime.stop());
}

fn saved(runtime: &Runtime, id: &str) -> Bundle {
    Store::new(scratch::saved(runtime, id)).open().unwrap()
}

#[test]
fn the_chat_lifecycle_creates_saves_reopens_and_deletes() {
    let (paths, runtime) = scratch::prepared("lifecycle");
    runtime.close_chat("nothing").unwrap();
    let id = runtime.create_chat(Some("Tea".to_owned()));
    let created = runtime.open_chat(&id).unwrap();
    assert_eq!(created.name.as_deref(), Some("Tea"));
    assert!(files(&paths).is_empty());
    assert!(runtime.list_chats().is_empty());
    assert!(matches!(runtime.delete_chat(&id), Err(Error::ChatNotFound)), "unsaved, there is nothing to delete");
    assert!(runtime.open_chat(&id).is_ok());

    runtime
        .with_chat(&id, |chat| {
            let message = HumanMessage::new(chat, &Config::default(), "Hello.".to_owned());
            let turn = Turn::new(Message::Human(message));
            let turn_id = turn.id;
            chat.register_turn(turn);
            let reply = ModelMessage::new(chat, &Config::default());
            chat.append_message(turn_id, Message::Model(Box::new(reply))).unwrap();
        })
        .unwrap();
    runtime.close_chat(&id).unwrap();
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)));
    let bundle = saved(&runtime, &id);
    let name = format!("{}_{}.db", created.time_created.jiff().strftime("%Y-%m-%d_%H-%M-%SZ"), &id[..8]);
    assert_eq!(files(&paths), [paths.chats_dir.join(name)], "named for its creation in UTC and its id");
    assert!(bundle.meta.time_saved.is_some());
    assert_eq!(bundle.meta.turn_count, 1);
    assert_eq!(bundle.meta.personas, ["User"]);
    assert_eq!(bundle.meta.characters, ["Assistant"]);
    assert_eq!(scratch::listed(&runtime, &id).unwrap().meta, bundle.meta);

    let reopened = runtime.open_chat(&id).unwrap();
    assert_eq!(reopened.to_bundle(), bundle);
    assert_eq!(runtime.open_chat(&id).unwrap(), reopened);

    runtime.delete_chat(&id).unwrap();
    assert!(files(&paths).is_empty());
    assert!(runtime.list_chats().is_empty());
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)));
    for error in [runtime.delete_chat(&id).unwrap_err(), runtime.open_chat(&id).unwrap_err()] {
        assert!(matches!(error, Error::ChatNotFound));
        assert_eq!(error.to_string(), "Chat not found.");
    }
}

#[test]
fn opening_normalizes_the_chat_and_writes_its_state_unless_temporary() {
    let paths = scratch::paths("open-normalizes");
    let a = uuid("a").to_string();
    write(&paths, &bundle(&a, None));
    let runtime = scratch::prepare(paths.clone());
    let chat = runtime.open_chat(&a).unwrap();
    assert_eq!(chat.state.participants.persona.preset, "User");
    assert_eq!(chat.state.participants.character.preset, "Assistant");
    let saved_a = saved(&runtime, &a);
    assert_eq!(saved_a.state, chat.state);
    assert_eq!(saved_a.meta.time_modified, None, "normalizing is no modification");

    runtime
        .with_chat(&a, |chat| {
            chat.state.participants.persona.preset = "Nobody".to_owned();
            chat.state.prompt.system_prompt.preset = Some("Missing".to_owned());
        })
        .unwrap();
    let chat = runtime.open_chat(&a).unwrap();
    assert_eq!(chat.state.participants.persona.preset, "User", "open already, normalized again");
    assert_eq!(chat.state.prompt.system_prompt.preset.as_deref(), Some("Default"));
    assert_eq!(saved(&runtime, &a).state, chat.state);

    let id = runtime.create_chat(None);
    runtime.open_chat(&id).unwrap();
    runtime.with_chat(&id, |chat| chat.state.participants.character.preset = "Nobody".to_owned()).unwrap();
    let chat = runtime.open_chat(&id).unwrap();
    assert_eq!(chat.state.participants.character.preset, "Assistant");
    assert_eq!(runtime.flush(), Vec::<String>::new());
    assert!(scratch::listed(&runtime, &id).is_none(), "new and untouched, it waits for a change or its close");
    runtime.close_chat(&id).unwrap();
    assert_eq!(saved(&runtime, &id).state, chat.state);

    let id = runtime.create_temporary_chat(None);
    runtime.with_chat(&id, |chat| chat.state.participants.persona.preset = "Nobody".to_owned()).unwrap();
    let chat = runtime.open_chat(&id).unwrap();
    assert_eq!(chat.state.participants.persona.preset, "User");
    assert_eq!(runtime.flush(), Vec::<String>::new());
    assert!(scratch::listed(&runtime, &id).is_none(), "temporary, normalized in memory only");
    assert_eq!(files(&paths).len(), 2);
}

#[test]
fn operations_that_save_write_the_chat() {
    let runtime = scratch::runtime("saving-operations");
    let id = runtime.create_chat(None);
    runtime
        .with_chat(&id, |chat| {
            for (turn_id, messages) in [("a", &["a1", "a2"][..]), ("b", &["b1"]), ("c", &["c1"])] {
                chat.register_turn(user_turn(turn_id, messages));
            }
        })
        .unwrap();
    let [a, b, c] = ["a", "b", "c"].map(uuid);

    assert_eq!(runtime.rename_chat(&id, " Tea  time ").unwrap(), "Tea time");
    assert_eq!(saved(&runtime, &id).meta.name.as_deref(), Some("Tea time"));
    assert_eq!(scratch::listed(&runtime, &id).unwrap().display_name, "Tea time");
    assert!(matches!(runtime.rename_chat(&id, " "), Err(Error::Chat(chat::Error::NameRequired))));

    let events = runtime.stream_events();
    let request = runtime.start_branch(&id, Branching::Move(vec![a], 2));
    let moved = match next_event(&events) {
        StreamEvent::Answered { request: answered, answer: Answer::Branched(moved) } if answered == request => moved,
        event => panic!("not the move's answer: {event:?}"),
    };
    let originals: Vec<Uuid> = moved.copies.iter().map(|(original, _)| *original).collect();
    assert_eq!((moved.from, originals), (0, vec![b, c, a]));
    let copy = moved.copies[2].1.clone();
    assert_eq!((copy.index, &copy), (2, &runtime.turn_view(&id, copy.id).unwrap()));
    let bundle = saved(&runtime, &id);
    assert_eq!((bundle.turns.len(), bundle.state.leaf), (6, Some(copy.id)), "beside the path it left");

    let tail = runtime.open_chat(&id).unwrap().tail_turn().unwrap().clone();
    let swiped = runtime.branch(&id, &Branching::DeleteSwipe(tail.id, tail.alternates[1].id())).unwrap();
    assert_eq!((swiped.from, swiped.copies[0].1.message_count()), (2, 1));
    assert_eq!(saved(&runtime, &id).turns.len(), 7);

    let before = scratch::listed(&runtime, &id).unwrap();
    let error = runtime.branch(&id, &Branching::Delete(vec![Uuid::nil()])).unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::TurnNotFound)));
    assert_eq!(runtime.flush(), Vec::<String>::new());
    assert_eq!(scratch::listed(&runtime, &id).unwrap(), before);
    let path = runtime.chat_view(&id).unwrap().turns.into_iter().map(|turn| turn.id).collect();
    runtime.branch(&id, &Branching::Delete(path)).unwrap();
    let bundle = saved(&runtime, &id);
    assert_eq!((bundle.meta.turn_count, bundle.turns.len()), (0, 7));

    assert!(matches!(runtime.rename_chat("zz", "Tea"), Err(Error::ChatNotFound)), "neither open nor listed");
    let error = runtime.restart_chat("zz").unwrap_err();
    assert!(matches!(error, Error::ChatNotLoaded));
    assert_eq!(error.to_string(), "Chat not loaded.");
}

fn chat_of_three(runtime: &Runtime) -> String {
    let id = runtime.create_chat(None);
    runtime
        .with_chat(&id, |chat| {
            for turn_id in ["a", "b", "c"] {
                chat.register_turn(user_turn(turn_id, &[&format!("{turn_id}1")]));
            }
        })
        .unwrap();
    id
}

fn transcript_ids(runtime: &Runtime, id: &str) -> Vec<Uuid> {
    let view = runtime.chat_view(id).unwrap();
    view.turns.into_iter().map(|turn| turn.id).collect()
}

#[test]
fn switching_the_leaf_saves_only_where_the_conversation_is() {
    let runtime = scratch::runtime("switch-leaf");
    let id = chat_of_three(&runtime);
    let [a, c] = ["a", "c"].map(uuid);
    let modified = runtime.open_chat(&id).unwrap().time_modified;
    runtime.switch_leaf(&id, Some(&Spot::owned(a))).unwrap();
    assert_eq!(transcript_ids(&runtime, &id), std::slice::from_ref(&a));
    let bundle = saved(&runtime, &id);
    assert_eq!(bundle.state.leaf, Some(a));
    assert_eq!(bundle.turns.len(), 3, "the branch left is kept");
    assert_eq!(bundle.meta.time_modified, modified, "nothing but the leaf");
    let entry = scratch::listed(&runtime, &id).unwrap();
    assert_eq!(entry.meta.turn_count, 1, "the catalog counts the path");
    assert_eq!(entry.meta.last_message_excerpt, "a1 says hi");

    runtime.switch_leaf(&id, None).unwrap();
    assert!(transcript_ids(&runtime, &id).is_empty());
    assert_eq!(saved(&runtime, &id).state.leaf, None);
    assert_eq!(scratch::listed(&runtime, &id).unwrap().meta.turn_count, 0);
    assert_eq!(scratch::listed(&runtime, &id).unwrap().meta.last_message_excerpt, "");

    runtime.switch_leaf(&id, Some(&Spot::owned(c))).unwrap();
    assert_eq!(transcript_ids(&runtime, &id), uuids(&["a", "b", "c"]));
    assert_eq!(saved(&runtime, &id).state.leaf, Some(c));
    let entry = scratch::listed(&runtime, &id).unwrap();
    assert_eq!(entry.meta.turn_count, 3);
    assert_eq!(entry.meta.last_message_excerpt, "c1 says hi");

    let error = runtime.switch_leaf(&id, Some(&Spot::owned(Uuid::nil()))).unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::TurnNotFound)));
    assert!(matches!(runtime.switch_leaf("zz", None), Err(Error::ChatNotLoaded)));
}

#[test]
fn a_turn_after_a_switch_shows_on_a_new_branch() {
    let runtime = scratch::runtime("switch-branch");
    let id = chat_of_three(&runtime);
    let [b, c, x] = ["b", "c", "x"].map(uuid);
    runtime.switch_leaf(&id, Some(&Spot::owned(b))).unwrap();
    runtime.with_chat(&id, |chat| chat.register_turn(user_turn("x", &["x1"]))).unwrap();
    assert_eq!(transcript_ids(&runtime, &id), uuids(&["a", "b", "x"]));
    let view = runtime.turn_view(&id, x).unwrap();
    assert_eq!(view.index, 2);
    assert_eq!(runtime.turn_view(&id, c).unwrap().index, 2, "on its own branch");
}

#[test]
fn a_turn_a_copy_replaced_is_enabled_and_disabled_through_its_copy() {
    let runtime = scratch::runtime("enable-replaced");
    let id = chat_of_three(&runtime);
    let (a, c) = (uuid("a"), uuid("c"));
    runtime.branch(&id, &Branching::Delete(vec![a])).unwrap();
    let disabled = runtime.set_turns_enabled(&id, std::slice::from_ref(&c), false).unwrap();
    assert_eq!(disabled[0].was, Some(c), "a copy in the shared turn's place");
    let again = runtime.set_turns_enabled(&id, std::slice::from_ref(&c), false).unwrap();
    assert!(again.is_empty(), "the copy already disabled");
    let enabled = runtime.set_turns_enabled(&id, std::slice::from_ref(&c), true).unwrap();
    assert!(enabled[0].enabled && enabled[0].id == disabled[0].id && enabled[0].was == Some(c));
}

#[test]
fn labeling_a_turn_saves_it() {
    let runtime = scratch::runtime("label-turn");
    let id = chat_of_three(&runtime);
    let b = uuid("b");
    assert_eq!(runtime.label_turn(&id, &Spot::owned(b), "  start ").unwrap().spot, Spot::owned(b));
    assert_eq!(saved(&runtime, &id).turns[1].label.as_deref(), Some("start"));
    let error = runtime.label_turn(&id, &Spot::owned(b), " ").unwrap_err();
    assert_eq!(error.to_string(), "Label must not be empty.");
    assert_eq!(saved(&runtime, &id).turns[1].label.as_deref(), Some("start"));
    runtime.clear_label(&id, &Spot::owned(b)).unwrap();
    assert_eq!(saved(&runtime, &id).turns[1].label, None, "a cleared label is gone from the file");
}

#[test]
fn forking_saves_the_turns_path_as_a_new_chat() {
    let runtime = scratch::runtime("fork");
    let id = chat_of_three(&runtime);
    let [a, b] = ["a", "b"].map(uuid);
    runtime.rename_chat(&id, "Tea").unwrap();
    runtime.label_turn(&id, &Spot::owned(a), "opening").unwrap();
    let before = saved(&runtime, &id);

    let fork = runtime.fork_chat(&id, &Spot::owned(b)).unwrap();
    assert_ne!(fork, id);
    assert_eq!(transcript_ids(&runtime, &fork), uuids(&["a", "b"]));
    let bundle = saved(&runtime, &fork);
    assert_eq!(bundle.state.leaf, Some(b));
    assert_eq!(bundle.turns.len(), 2);
    assert_eq!(bundle.turns[0].label.as_deref(), Some("opening"));
    assert_eq!(bundle.meta.name.as_deref(), Some("Tea"));
    let entry = scratch::listed(&runtime, &fork).unwrap();
    assert_eq!(entry.meta.turn_count, 2);
    assert_eq!(entry.meta.last_message_excerpt, "b1 says hi");
    assert_eq!(saved(&runtime, &id), before, "the original is left as it was");
    assert_eq!(transcript_ids(&runtime, &id), uuids(&["a", "b", "c"]));

    runtime.with_chat(&id, |chat| chat.streaming = true).unwrap();
    let error = runtime.fork_chat(&id, &Spot::owned(b)).unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::StreamingInProgress)));
    runtime.with_chat(&id, |chat| chat.streaming = false).unwrap();
    assert!(matches!(runtime.fork_chat(&id, &Spot::owned(Uuid::nil())), Err(Error::Chat(chat::Error::TurnNotFound))));
    assert_eq!(runtime.list_chats().len(), 2, "a refused fork makes no chat");
}

#[test]
fn editing_a_message_formats_it() {
    let runtime = scratch::runtime("edit-message");
    let id = runtime.create_chat(None);
    let [a, a1] = ["a", "a1"].map(uuid);
    runtime.with_chat(&id, |chat| chat.register_turn(user_turn("a", &["a1"]))).unwrap();
    let turn = runtime.edit_message(&id, a, a1, "  Hello.\n").unwrap();
    assert_eq!(turn, runtime.turn_view(&id, a).unwrap());
    assert_eq!(turn.active().unwrap().content(), "Hello.");
    let content = runtime.with_chat(&id, |chat| chat.find_message(a1).unwrap().content().to_owned()).unwrap();
    assert_eq!(content, "Hello.");
    assert!(matches!(runtime.edit_message(&id, a, Uuid::nil(), "x"), Err(Error::Chat(chat::Error::MessageNotFound))));
    assert!(matches!(runtime.edit_message("zz", a, a1, "x"), Err(Error::ChatNotLoaded)));
}

#[test]
fn an_added_message_takes_its_role_and_the_formatting() {
    let runtime = scratch::runtime("add-message");
    let id = runtime.create_chat(None);
    let (config, state) = (runtime.config(), runtime.open_chat(&id).unwrap().state);
    let persona = state.speaker(&config, Kind::Persona);
    let cases = [
        (Role::User, "  Hello.\n", persona.clone(), "Hello.".to_owned()),
        (Role::Assistant, "{{user}} waves.", state.speaker(&config, Kind::Character), format!("{persona} waves.")),
        (Role::System, "Night falls.", "System".to_owned(), "Night falls.".to_owned()),
    ];
    for (role, text, participant, content) in cases {
        let turn = runtime.add_message(&id, role, text).unwrap();
        assert_eq!(turn, runtime.turn_view(&id, turn.id).unwrap());
        let message = turn.active().unwrap();
        assert_eq!(
            (message.role(), message.participant().to_owned(), message.content().to_owned()),
            (role, participant, content)
        );
        let counted = message.current_tokens().content;
        assert!(message.model().is_none() && counted.is_none(), "{role:?}: written, counted later");
    }
    runtime.with_chat(&id, |chat| chat.streaming = true).unwrap();
    let before = runtime.open_chat(&id).unwrap();
    let error = runtime.add_message(&id, Role::User, "More.").unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::StreamingInProgress)));
    assert_eq!(runtime.open_chat(&id).unwrap(), before, "refused, nothing changes");
}

#[test]
fn rewrite_rules_change_a_message_by_its_role_when_added_seeded_or_edited_on_edit_only_when_asked() {
    let runtime = scratch::runtime("regex-rewrite");
    let save = |kind, name, values: Value| runtime.save_library_object(kind, None, name, &map(values)).unwrap();
    save(Kind::RegexScript, "Mine", json!({"global": true, "pattern": "/um, /gi", "applies_to": ["your_messages"]}));
    let theirs = json!({"pattern": "/(\\w+)!/g", "replacement": "$1.", "applies_to": ["replies"], "run_on_edit": true});
    save(Kind::RegexScript, "Theirs", theirs);
    save(Kind::Character, "Nyx", json!({"description": "", "greetings": ["Hi!"], "regex_scripts": ["Theirs"]}));
    let id = runtime.create_chat(None);
    runtime.update_chat_settings(&id, &settings_patch!(character: Some("Nyx".to_owned()))).unwrap();
    let mut said = vec![runtime.open_chat(&id).unwrap().turns[0].alternates[0].content().to_owned()];
    for (role, text) in [(Role::User, "Um, wow, {{char}}!"), (Role::Assistant, "Yes!"), (Role::System, "Um, no!")] {
        said.push(runtime.add_message(&id, role, text).unwrap().active().unwrap().content().to_owned());
    }
    assert_eq!(said, ["Hi.", "wow, Nyx!", "Yes.", "Um, no!"]);
    let chat = runtime.open_chat(&id).unwrap();
    let (mine, theirs) = (&chat.turns[1], &chat.turns[2]);
    let mine = runtime.edit_message(&id, mine.id, mine.alternates[0].id(), "Um, again!").unwrap();
    let theirs = runtime.edit_message(&id, theirs.id, theirs.alternates[0].id(), "No!").unwrap();
    let edited = [mine, theirs].map(|turn| turn.active().unwrap().content().to_owned());
    assert_eq!(edited, ["Um, again!", "No."], "only a rule that runs on edit");
}

#[test]
fn a_turn_holding_the_most_swipes_refuses_another() {
    let runtime = scratch::runtime("swipe-limit");
    let id = runtime.create_chat(None);
    connect(&runtime, &id);
    let said =
        |n: usize| Message::Human(HumanMessage::with_participant(Role::Assistant, "Aria".to_owned(), n.to_string()));
    let turn = runtime
        .with_chat(&id, |chat| {
            let mut turn = Turn::new(said(0));
            turn.alternates.extend((1..chat::SWIPE_LIMIT).map(said));
            let turn_id = turn.id;
            chat.register_turn(turn);
            turn_id
        })
        .unwrap();
    let error = runtime.prepare_chat_swipe(&id, turn).map(drop).unwrap_err();
    assert!(error.is_refusal() && error.to_string() == "This turn holds the most swipes it can.", "{error}");
    assert!(!runtime.with_chat(&id, |chat| chat.streaming).unwrap(), "nothing claimed");
    let appended = runtime.with_chat(&id, |chat| chat.append_message(turn, said(0))).unwrap();
    assert!(matches!(appended, Err(chat::Error::SwipesFull)), "{appended:?}");
}

#[test]
fn turn_operations_return_the_turn_unsaved_or_change_nothing() {
    let runtime = scratch::runtime("turn-operations");
    let [a, a1, b1] = ["a", "a1", "b1"].map(uuid);
    let id = runtime.create_chat(None);
    runtime
        .with_chat(&id, |chat| {
            chat.register_turn(user_turn("a", &["a1", "a2", "a3"]));
            let mut model = ModelMessage::new(chat, &Config::default());
            model.id = b1;
            model.reasoning = Arc::new("Hmm.".into());
            chat.register_turn(Turn::new(Message::Model(Box::new(model))));
        })
        .unwrap();
    runtime.rename_chat(&id, "Tea").unwrap();
    let saved_before = saved(&runtime, &id);
    let path = scratch::listed(&runtime, &id).unwrap().path;
    let active = |runtime: &Runtime| runtime.open_chat(&id).unwrap().turns[0].active_message;

    let left = runtime.swipe_turn(&id, a, Direction::Left).unwrap();
    assert_eq!(left, runtime.turn_view(&id, a).unwrap());
    assert_eq!((left.active_message, active(&runtime)), (Some(2), Some(2)));
    let right = runtime.swipe_turn(&id, a, Direction::Right).unwrap();
    assert_eq!(right, runtime.turn_view(&id, a).unwrap());
    assert_eq!(right.active().unwrap().id(), a1);

    runtime.set_turns_enabled(&id, std::slice::from_ref(&a), false).unwrap();
    let b = runtime.open_chat(&id).unwrap().turns[1].id;
    let before = runtime.open_chat(&id).unwrap().turns[0].clone();
    let disabled = runtime.set_turns_enabled(&id, &[a, b], false).unwrap();
    assert_eq!(disabled, [runtime.turn_view(&id, b).unwrap()], "the turn already disabled left alone");
    assert!(!disabled[0].enabled && runtime.open_chat(&id).unwrap().turns[0] == before);
    let error = runtime.set_turns_enabled(&id, &[a, Uuid::nil()], true).unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::TurnNotFound)));
    assert!(!runtime.open_chat(&id).unwrap().turns[0].enabled, "an unknown turn changes none");
    assert_eq!(runtime.set_turns_enabled(&id, &[a, b], true).unwrap().len(), 2);
    let twice = runtime.set_turns_enabled(&id, &[a, a], false).unwrap();
    assert!(twice.len() == 1 && !runtime.turn_view(&id, a).unwrap().enabled, "a turn listed twice set once");
    runtime.set_turns_enabled(&id, std::slice::from_ref(&a), true).unwrap();

    let b = runtime.open_chat(&id).unwrap().turns[1].id;
    let edited = runtime.edit_reasoning(&id, b, b1, "Thought it through.").unwrap();
    assert_eq!(edited.id, b);
    assert_eq!(edited, runtime.turn_view(&id, edited.id).unwrap());
    let model = edited.active().unwrap().model().unwrap();
    assert_eq!(model.reasoning.as_str(), "Thought it through.");

    assert_eq!(Store::new(&path).open().unwrap(), saved_before);
    let chat = runtime.open_chat(&id).unwrap();
    assert!(chat.time_modified > chat.time_saved, "left for the writer");

    let error = runtime.swipe_turn(&id, Uuid::nil(), Direction::Left).unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::TurnNotFound)));
    assert!(matches!(runtime.edit_reasoning(&id, b, Uuid::nil(), "x"), Err(Error::Chat(chat::Error::MessageNotFound))));
    assert!(matches!(runtime.swipe_turn("zz", a, Direction::Right), Err(Error::ChatNotLoaded)));
    let error = runtime.edit_reasoning(&id, a, a1, "Why.").unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::ReasoningNotModel)));
    assert_eq!(error.to_string(), "Only a model message has reasoning.");
    runtime.with_chat(&id, |chat| chat.streaming = true).unwrap();
    let before = runtime.open_chat(&id).unwrap();
    let error = runtime.swipe_turn(&id, a, Direction::Right).unwrap_err();
    assert!(matches!(error, Error::Chat(chat::Error::StreamingInProgress)));
    assert_eq!(error.to_string(), "Streaming in progress.");
    assert_eq!(runtime.open_chat(&id).unwrap(), before, "refused, nothing changes");
}

#[test]
fn a_settings_patch_returns_the_greetings_turn_it_swaps() {
    let runtime = scratch::runtime("settings-seeding");
    let values = serde_json::json!({"description": "Cat.", "greetings": ["Hi.", "Back?"]});
    let values = values.as_object().unwrap();
    runtime.save_library_object(ashyo::config::Kind::Character, None, "Nyx", values).unwrap();
    let values = serde_json::json!({"description": "Owl.", "greetings": ["Hoo."]});
    runtime.save_library_object(ashyo::config::Kind::Character, None, "Hoot", values.as_object().unwrap()).unwrap();
    let id = runtime.create_chat(None);
    let persona = settings_patch!(persona: Some("User".to_owned()));
    let unchanged = GreetingChange::default();
    assert_eq!(runtime.update_chat_settings(&id, &persona).unwrap(), unchanged);
    let character = |name: &str| settings_patch!(character: Some(name.to_owned()));
    let seeded = runtime.update_chat_settings(&id, &character("Nyx")).unwrap();
    assert_eq!(seeded.removed, None);
    let seeded = seeded.seeded.unwrap();
    let turn_id = runtime.open_chat(&id).unwrap().turns[0].id;
    assert_eq!(seeded, runtime.turn_view(&id, turn_id).unwrap());
    assert_eq!((seeded.index, seeded.message_count()), (0, 2));
    assert_eq!(seeded.active().unwrap().content(), "Hi.");
    assert_eq!(runtime.update_chat_settings(&id, &character("Nyx")).unwrap(), unchanged);
    let change = runtime.update_chat_settings(&id, &character("Hoot")).unwrap();
    assert_eq!(change.removed, Some(turn_id));
    let seeded = change.seeded.unwrap();
    assert_eq!(seeded.active().unwrap().content(), "Hoo.");
    runtime.save_library_object(Kind::Persona, None, "Ada", &serde_json::Map::new()).unwrap();
    let change = runtime.update_chat_settings(&id, &settings_patch!(persona: Some("Ada".to_owned()))).unwrap();
    assert_eq!(change.removed, Some(seeded.id), "a persona switch reseeds an untouched greeting");
    let seeded = change.seeded.unwrap();
    runtime.rename_preset(Kind::Persona, "Ada", "Ida").unwrap();
    runtime.delete_preset(Kind::Persona, "Ida").unwrap();
    assert_eq!(runtime.open_chat(&id).unwrap().turns[..], [Arc::clone(&seeded.turn)], "a rename or deletion does not");
    let change = runtime.update_chat_settings(&id, &character("Assistant")).unwrap();
    assert_eq!(change.removed, Some(seeded.id));
    assert_eq!(change.seeded, None);
    assert!(runtime.open_chat(&id).unwrap().turns.is_empty());
    let said = runtime.add_message(&id, Role::Assistant, "Hi.").unwrap();
    let change = runtime.update_chat_settings(&id, &character("Hoot")).unwrap();
    assert_eq!(change.removed, Some(said.id), "a message sent as the character alone counts as greetings");
}

const STALE_RECORD: &str = r#"{"kind":"context_record","version":0,"items":[]}"#;

fn connect(runtime: &Runtime, id: &str) {
    let patch = settings_patch!(connection_provider: Some(Some(koboldcpp::KEY)));
    runtime.update_chat_settings(id, &patch).unwrap();
}

fn record_reply(runtime: &Runtime, id: &str, content: &str) -> Uuid {
    let config = runtime.config();
    let chat = runtime.open_chat(id).unwrap();
    let snapshot = full_snapshot(&chat, &config, RequestType::Completion, None);
    let message_id = add_model_turn(runtime, id, content);
    runtime.with_chat(id, |chat| chat.keep_snapshot(message_id, snapshot)).unwrap();
    message_id
}

fn record_evicting_reply(runtime: &Runtime, id: &str, evicted: usize, strategy: EvictionStrategy) {
    let chat = runtime.open_chat(id).unwrap();
    let mut snapshot = full_snapshot(&chat, &runtime.config(), RequestType::Completion, None);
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
fn the_context_marker_names_the_oldest_message_the_latest_reply_s_prompt_kept() {
    let runtime = scratch::runtime("context-marker");
    let id = runtime.create_chat(None);
    let turns = said_turns(&runtime, &id, 4);
    assert_eq!(runtime.context_marker(&id), None, "no reply yet");
    record_evicting_reply(&runtime, &id, 2, EvictionStrategy::OldestFirst);
    assert_eq!(runtime.context_marker(&id), Some(turns[2]), "from the prompt held in memory");
    scratch::saved(&runtime, &id);
    runtime.close_chat(&id).unwrap();
    runtime.open_chat(&id).unwrap();
    assert_eq!(runtime.context_marker(&id), None, "while its record is read");
    wait_until("the record was never read", || runtime.context_marker(&id) == Some(turns[2]));
    record_evicting_reply(&runtime, &id, 1, EvictionStrategy::Priority);
    assert_eq!(runtime.context_marker(&id), None, "a prompt that evicted example messages alone");
    let scratch = runtime.create_temporary_chat(None);
    let turns = said_turns(&runtime, &scratch, 3);
    record_evicting_reply(&runtime, &scratch, 1, EvictionStrategy::OldestFirst);
    assert_eq!(runtime.context_marker(&scratch), Some(turns[1]), "a temporary chat's prompt in memory");
    add_model_turn(&runtime, &scratch, "Unrecorded.");
    assert_eq!(runtime.context_marker(&scratch), None, "a latest reply with no record");
}

#[test]
fn the_context_marker_keeps_to_its_message_through_an_edit_and_a_move_hides_it() {
    let runtime = scratch::runtime("context-marker-copies");
    let id = runtime.create_chat(None);
    let turns = said_turns(&runtime, &id, 4);
    record_evicting_reply(&runtime, &id, 2, EvictionStrategy::OldestFirst);
    runtime.branch(&id, &Branching::Delete(vec![turns[0]])).unwrap();
    assert_eq!(runtime.context_marker(&id), Some(turns[2]), "shared into the branch the delete made");
    let said = runtime.with_chat(&id, |chat| chat.find_turn(turns[2]).unwrap().alternates[0].id()).unwrap();
    let edited = runtime.edit_message(&id, turns[2], said, "Edited.").unwrap().id;
    assert_ne!(edited, turns[2], "the edit copied the shared turn");
    assert_eq!(runtime.context_marker(&id), Some(edited), "on the copy the edit made");
    let reply = runtime.with_chat(&id, |chat| chat.tail_turn().unwrap().id).unwrap();
    runtime.branch(&id, &Branching::Move(vec![reply], 2)).unwrap();
    assert_eq!(runtime.context_marker(&id), Some(edited), "a move below it copies the reply, not its message");
    runtime.branch(&id, &Branching::Move(vec![turns[1]], 1)).unwrap();
    assert_eq!(runtime.context_marker(&id), None, "gone with the copies a move of it made");
}

fn add_stale_record(path: &Path) {
    let connection = rusqlite::Connection::open(path).unwrap();
    connection.execute("INSERT INTO record (data) VALUES (?1)", [STALE_RECORD]).unwrap();
}

fn count_records(path: &Path) -> i64 {
    let connection = rusqlite::Connection::open(path).unwrap();
    connection.query_row("SELECT count(*) FROM record", [], |row| row.get(0)).unwrap()
}

#[test]
fn closing_a_chat_sweeps_its_context_records() {
    let runtime = scratch::runtime("context-lifecycle");
    let id = runtime.create_chat(None);
    connect(&runtime, &id);
    add_user_turn(&runtime, &id, "Begin.");
    record_reply(&runtime, &id, "Very well.");
    add_user_turn(&runtime, &id, "Continue.");
    let second = record_reply(&runtime, &id, "As you wish.");
    let path = scratch::saved(&runtime, &id);
    assert!(!runtime.close_chat(&id).unwrap(), "written already, it closes at once");
    assert_eq!(runtime.flush(), Vec::<String>::new());
    add_stale_record(&path);
    assert_eq!(count_records(&path), 3);

    runtime.open_chat(&id).unwrap();
    add_user_turn(&runtime, &id, "Onward.");
    assert!(runtime.close_chat(&id).unwrap(), "the new turn is left to the writer");
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)));
    assert_eq!(runtime.flush(), Vec::<String>::new());
    assert_eq!(count_records(&path), 2, "a record left from before the chat was opened");

    runtime.open_chat(&id).unwrap();
    let itemization = runtime.read_message_itemization(&id, second).unwrap();
    assert_eq!(itemization.status, ItemizationStatus::Recorded);
    let items = itemization.prompt.unwrap().items;
    let contents: Vec<&str> = items.iter().map(|item| item.candidate.content.as_str()).collect();
    assert!(contents.ends_with(&["Begin.", "Very well.", "Continue."]));
}

#[test]
fn the_context_gc_task_sweeps_the_records_of_open_chats() {
    let runtime = Arc::new(scratch::runtime("context-gc"));
    let id = runtime.create_chat(None);
    connect(&runtime, &id);
    add_user_turn(&runtime, &id, "Begin.");
    let reply = record_reply(&runtime, &id, "Very well.");
    scratch::saved(&runtime, &id);
    let chat = runtime.open_chat(&id).unwrap();
    let continued = full_snapshot(&chat, &runtime.config(), RequestType::CompletionContinue, None);
    runtime.with_chat(&id, |chat| chat.keep_snapshot(reply, continued)).unwrap();
    let path = scratch::saved(&runtime, &id);
    assert_eq!(count_records(&path), 2, "a reply recorded again, as a continue records it, leaves its old record");
    let looping = run_loop(&runtime);
    wait_until("the context-gc task never ran", || count_records(&path) == 1);
    runtime.stop();
    looping.join().unwrap();
}

#[test]
fn a_failed_sweep_is_logged_once() {
    let runtime = Arc::new(scratch::runtime("task-failure"));
    let id = runtime.create_chat(None);
    runtime.with_chat(&id, Chat::mark_modified).unwrap();
    let path = scratch::saved(&runtime, &id);
    fs::write(&path, "not a database, though long enough to have a header").unwrap();
    let mark = logs::mark();
    let looping = run_loop(&runtime);
    wait_until("the failure was never logged", || !logs::reports_since(mark, &id).is_empty());
    thread::sleep(Duration::from_millis(350));
    runtime.stop();
    looping.join().unwrap();
    let reports = logs::reports_since(mark, &id);
    assert_eq!(reports.len(), 1, "{reports:?}");
    let failure = format!("ERROR ashyo::runtime::writer Could not sweep the context store of chat {id}: ");
    assert!(reports[0].starts_with(&failure), "{}", reports[0]);
}

#[test]
fn a_temporary_chat_is_never_saved_and_records_nothing() {
    let paths = scratch::paths("temporary");
    let runtime = Arc::new(scratch::prepare(paths.clone()));
    let id = runtime.create_temporary_chat(Some("Scratch".to_owned()));
    assert_eq!(runtime.open_chat(&id).unwrap().name.as_deref(), Some("Scratch"));
    connect(&runtime, &id);
    add_user_turn(&runtime, &id, "Hello.");
    let reply = add_model_turn(&runtime, &id, "Nothing persists.");
    runtime.rename_chat(&id, "Other").unwrap();
    let turn = runtime.open_chat(&id).unwrap().tail_turn().unwrap().id;
    runtime.edit_message(&id, turn, reply, "Still nothing.").unwrap();
    let first = runtime.open_chat(&id).unwrap().turns[0].id;
    let moved = runtime.branch(&id, &Branching::Move(vec![first], 1)).unwrap();
    runtime.branch(&id, &Branching::Delete(vec![moved.copies[1].1.id])).unwrap();
    assert_eq!(runtime.open_chat(&id).unwrap().name.as_deref(), Some("Other"));

    let registered = runtime.create_chat(None);
    runtime.with_chat(&registered, Chat::mark_modified).unwrap();
    let looping = run_loop(&runtime);
    wait_until("the writer never ran", || scratch::listed(&runtime, &registered).is_some());
    runtime.stop();
    looping.join().unwrap();
    assert_eq!(files(&paths).len(), 1);
    assert!(scratch::listed(&runtime, &id).is_none());
    assert!(matches!(runtime.delete_chat(&id), Err(Error::ChatNotFound)));

    runtime.close_chat(&id).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    assert_eq!(files(&paths).len(), 1);
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)));
    assert!(matches!(runtime.open_chat(&id), Err(Error::ChatNotFound)));
}

#[test]
fn discarding_the_temporary_chat_needs_one_open() {
    let runtime = scratch::runtime("discard-temporary");
    let error = runtime.discard_temporary_chat("nothing").unwrap_err();
    assert!(matches!(error, Error::ChatNotFound));
    let replaced = runtime.create_temporary_chat(None);
    let current = runtime.create_temporary_chat(None);
    assert!(matches!(runtime.with_chat(&replaced, |_| ()), Err(Error::ChatNotLoaded)));
    runtime.discard_temporary_chat(&replaced).unwrap();
    assert!(runtime.with_chat(&current, |_| ()).is_ok());
    runtime.discard_temporary_chat(&current).unwrap();
    assert!(matches!(runtime.with_chat(&current, |_| ()), Err(Error::ChatNotLoaded)));
    assert!(matches!(runtime.discard_temporary_chat(&current), Err(Error::ChatNotFound)));
}

#[test]
fn a_ui_update_is_kept_only_once_saved() {
    let (paths, runtime) = scratch::prepared("ui-update");
    let cases = [
        (json!({"render_markdown": false, "color_scheme": "red"}), "config.ui.color_scheme"),
        (json!({"render_markdown": false, "message_font_size": "large"}), "config.ui.message_font_size"),
    ];
    for (change, path) in cases {
        let (Error::Config(error) | Error::InvalidValue { source: error, .. }) =
            runtime.update_ui(&map(change)).unwrap_err()
        else {
            panic!("a config error");
        };
        assert_eq!(error.path(), Some(path));
        assert_eq!(runtime.config(), Config::default());
        assert!(!paths.config_file.exists());
    }
    let blocking = paths.config_file.with_extension("tmp");
    fs::create_dir_all(&blocking).unwrap();
    let error = runtime.update_ui(&map(json!({"render_markdown": false}))).unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error}");
    assert_eq!(runtime.config(), Config::default(), "unsaved, unkept");
    assert!(!paths.config_file.exists());
    fs::remove_dir(blocking).unwrap();
    runtime.update_ui(&map(json!({"color_scheme": "rose_mist", "show_message_indices": false}))).unwrap();
    let mut expected = Config::default();
    expected.ui.color_scheme = ColorScheme::RoseMist;
    expected.ui.show_message_indices = false;
    assert_eq!(runtime.config(), expected);
    assert_eq!(Config::load(&paths.config_file).unwrap(), expected);
    runtime.update_ui(&map(json!({"color_scheme": "ashyo_dark"}))).unwrap();
    let saved: Value = serde_json::from_str(&fs::read_to_string(&paths.config_file).unwrap()).unwrap();
    assert_eq!(saved, json!({"version": 0, "ui": {"show_message_indices": false}}));
}

struct HeldBackend {
    port: u16,
    arrivals: mpsc::Receiver<()>,
    release: Arc<(Mutex<bool>, Condvar)>,
}

impl HeldBackend {
    fn start(first: i64, later: i64) -> HeldBackend {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (arrive, arrivals) = mpsc::channel();
        let release: Arc<(Mutex<bool>, Condvar)> = Arc::default();
        let gate = Arc::clone(&release);
        let arrived = Arc::new(AtomicUsize::new(0));
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let (arrive, gate, arrived) = (arrive.clone(), Arc::clone(&gate), Arc::clone(&arrived));
                thread::spawn(move || {
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    while reader.read_line(&mut line).unwrap_or(0) > 0 && !line.ends_with("\r\n\r\n") {}
                    let value = if arrived.fetch_add(1, Ordering::SeqCst) == 0 { first } else { later };
                    let _ = arrive.send(());
                    let (open, opened) = &*gate;
                    let open = open.lock().unwrap();
                    drop(opened.wait_while(open, |open| !*open).unwrap());
                    let body = format!(r#"{{"value":{value}}}"#);
                    let head =
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                });
            }
        });
        HeldBackend { port, arrivals, release }
    }

    fn arrived(&self) {
        self.arrivals.recv_timeout(Duration::from_secs(10)).expect("a request arrives");
    }

    fn release(&self) {
        let (open, opened) = &*self.release;
        *open.lock().unwrap() = true;
        opened.notify_all();
    }
}

fn closed_koboldcpp_chat(runtime: &Runtime, port: u16) -> String {
    let id = runtime.create_chat(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(koboldcpp::KEY)),
        connection_overrides: map(json!({"address": "127.0.0.1", "port": port})),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    runtime.close_chat(&id).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    id
}

fn context_size(runtime: &Runtime, id: &str) -> Value {
    let config = runtime.config();
    runtime.with_chat(id, |chat| chat.setting(&config, Kind::Connection, "context_size").unwrap().value).unwrap()
}

fn next_event(events: &mpsc::Receiver<StreamEvent>) -> StreamEvent {
    events.recv_timeout(Duration::from_secs(10)).expect("an event arrives")
}

#[test]
fn opening_a_chat_returns_before_its_connection_answers() {
    let runtime = scratch::runtime("open-unanswered");
    let backend = HeldBackend::start(13312, 13312);
    let id = closed_koboldcpp_chat(&runtime, backend.port);
    let events = runtime.stream_events();
    let chat = runtime.open_chat(&id).unwrap();
    backend.arrived();
    let config = runtime.config();
    let size = chat.setting(&config, Kind::Connection, "context_size");
    assert_eq!(size.unwrap().value, Value::Null, "opened with nothing learned");
    backend.release();
    assert!(matches!(
        next_event(&events),
        StreamEvent::Refreshed { chat_id } if chat_id == id
    ));
    assert_eq!(context_size(&runtime, &id), json!(13312));
}

#[test]
fn a_refresh_answers_only_the_opening_it_was_started_for() {
    let runtime = scratch::runtime("refresh-opening");
    let backend = HeldBackend::start(13312, 8192);
    let id = closed_koboldcpp_chat(&runtime, backend.port);
    let events = runtime.stream_events();
    let mark = logs::mark();
    runtime.open_chat(&id).unwrap();
    backend.arrived();
    runtime.close_chat(&id).unwrap();
    assert_eq!(runtime.flush(), Vec::<String>::new());
    runtime.open_chat(&id).unwrap();
    backend.arrived();
    backend.release();
    assert!(matches!(
        next_event(&events),
        StreamEvent::Refreshed { chat_id } if chat_id == id
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    while logs::reports_since(mark, &id).is_empty() {
        assert!(Instant::now() < deadline, "the stale answer was not dropped");
        thread::sleep(Duration::from_millis(5));
    }
    let reports = logs::reports_since(mark, &id);
    assert!(reports[0].starts_with("WARN "), "{reports:?}");
    assert!(reports[0].contains("learned nothing"), "{reports:?}");
    assert_eq!(context_size(&runtime, &id), json!(8192), "the reopening's answer, the first opening's dropped");
    assert!(events.try_recv().is_err(), "nothing sent for the first opening");
}

#[test]
fn a_refresh_answering_a_closed_chat_is_dropped_quietly() {
    let runtime = scratch::runtime("refresh-closed");
    let backend = HeldBackend::start(13312, 13312);
    let id = closed_koboldcpp_chat(&runtime, backend.port);
    let events = runtime.stream_events();
    let mark = logs::mark();
    runtime.open_chat(&id).unwrap();
    backend.arrived();
    runtime.close_chat(&id).unwrap();
    backend.release();
    let dropped = |line: &String| line.contains(&id) && line.contains("Dropped");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !logs::lines_since(mark).iter().any(dropped) {
        assert!(Instant::now() < deadline, "the answer was not dropped");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(logs::reports_since(mark, &id), Vec::<String>::new());
    assert!(events.try_recv().is_err(), "nothing sent for the closed chat");
}

#[test]
fn a_panicking_worker_is_logged_and_the_runtime_goes_on() {
    let runtime = scratch::runtime("worker-panic");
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
    let id = runtime.create_chat(None);
    assert!(runtime.with_chat(&id, |_| ()).is_ok(), "the runtime's lock is taken still");
}

fn history(name: &str) -> (PathBuf, History) {
    let path = scratch::dir(name).join("history.jsonl");
    (path.clone(), History::new(path))
}

fn at(n: usize) -> jiff::Timestamp {
    format!("2026-08-02T10:00:{n:02}Z").parse().unwrap()
}

fn texts(entries: &[HistoryEntry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.text.as_str()).collect()
}

fn lines(path: &Path) -> Vec<String> {
    (fs::read_to_string(path).unwrap().lines())
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["text"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn sends_are_logged_and_a_repeat_reads_at_its_newest() {
    let (path, history) = history("history-line");
    assert!(history.read().unwrap().is_empty());
    assert!(history.append("  ", at(0), HISTORY_LIMIT).unwrap().is_empty());
    assert!(!path.exists(), "reading and a blank send touch nothing");
    history.append("hello\nthere", at(1), HISTORY_LIMIT).unwrap();
    let entries = history.append("hello\nthere", at(2), HISTORY_LIMIT).unwrap();
    assert_eq!(entries, [HistoryEntry { text: "hello\nthere".to_owned(), at: at(2) }]);
    assert_eq!(history.read().unwrap(), entries);
    let file = fs::read_to_string(&path).unwrap();
    let lines: Vec<Value> = file.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(lines.len(), 2, "every send a line");
    for (line, second) in lines.iter().zip(1..) {
        let keys: Vec<&String> = line.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["text", "at"]);
        assert_eq!(line["text"], "hello\nthere");
        assert_eq!(line["at"].as_str().unwrap().parse::<jiff::Timestamp>().unwrap(), at(second));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600,
            "readable and writable by the file's owner alone"
        );
    }
}

#[test]
fn a_torn_last_line_is_skipped_and_never_appended_to() {
    let (path, history) = history("history-torn");
    history.append("one", at(0), HISTORY_LIMIT).unwrap();
    let whole = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{whole}{{\"text\":\"torn")).unwrap();
    assert_eq!(texts(&history.read().unwrap()), ["one"]);
    let entries = history.append("two", at(1), HISTORY_LIMIT).unwrap();
    assert_eq!(texts(&entries), ["two", "one"]);
    assert!(fs::read_to_string(&path).unwrap().contains("torn\n{\"text\":\"two\""));
}

#[test]
fn past_its_limit_the_history_keeps_the_newest_entries() {
    type Case<'a> = (&'a [&'a str], usize, &'a [&'a str], &'a [&'a str]);
    let cases: &[Case] = &[
        (&["one", "two", "three", "one"], 4, &["one", "three", "two"], &["one", "two", "three", "one"]),
        (&["a", "b", "a", "c"], 3, &["c", "a", "b"], &["b", "a", "c"]),
        (&["a", "a", "a", "a"], 3, &["a"], &["a"]),
        (&["one", "two"], 0, &["two"], &["two"]),
    ];
    for (case, &(sends, limit, entries, lines_after)) in cases.iter().enumerate() {
        let (path, history) = history(&format!("history-limit-{case}"));
        let mut returned = Vec::new();
        for (n, text) in sends.iter().enumerate() {
            returned = history.append(text, at(n), limit).unwrap();
        }
        assert_eq!(texts(&returned), entries, "{sends:?} returned");
        assert_eq!(texts(&history.read().unwrap()), entries, "{sends:?} read");
        assert_eq!(lines(&path), lines_after, "{sends:?} on file");
    }
    let (path, history) = history("history-limit");
    for n in 0..=HISTORY_LIMIT {
        history.append(&format!("send {n}"), at(0), HISTORY_LIMIT).unwrap();
    }
    let on_file = lines(&path);
    assert_eq!(on_file.len(), HISTORY_LIMIT);
    assert_eq!((on_file.first().unwrap().as_str(), on_file.last().unwrap().as_str()), ("send 1", "send 1000"));
    assert_eq!(history.read().unwrap()[0].text, "send 1000");
}

#[test]
fn a_chat_s_status_reuses_a_passed_settings_check_until_they_or_the_auth_file_s_stat_change() {
    let paths = scratch::paths("chat-status");
    let runtime = scratch::prepare(paths.clone());
    let id = runtime.create_chat(None);
    stage_stub_account(&runtime);
    let connection = map(json!({"model": "m", "account": "Stub"}));
    let patch = settings_patch!(connection_provider: Some(Some(openrouter::KEY)), connection_overrides: connection);
    runtime.update_chat_settings(&id, &patch).unwrap();
    let status = runtime.chat_status(&id).unwrap();
    let named = (status.persona.as_str(), status.character.as_str(), status.model.as_deref(), status.can_continue);
    assert_eq!(named, ("User", "Assistant", Some("m"), false));
    let file = &paths.credentials_file;
    let (text, modified) = (fs::read_to_string(file).unwrap(), fs::metadata(file).unwrap().modified().unwrap());
    let rewrite = |contents: &str, at: std::time::SystemTime| {
        fs::write(file, contents).unwrap();
        fs::File::options().write(true).open(file).unwrap().set_modified(at).unwrap();
    };
    rewrite(&"x".repeat(text.len()), modified);
    assert_eq!(runtime.chat_status(&id).unwrap(), status, "the auth file unread while its stat stands");
    runtime.update_chat_settings(&id, &chat::SettingsPatch::default()).unwrap();
    let (built, error) = (runtime.chat_settings(&id).unwrap_err(), runtime.chat_status(&id).unwrap_err());
    assert_eq!((error.to_string(), error.is_refusal()), (built.to_string(), built.is_refusal()), "as the build");
    rewrite(&text, modified);
    assert_eq!(runtime.chat_status(&id).unwrap(), status, "a failure checked again whatever the stat");
    rewrite(&"x".repeat(text.len()), modified + Duration::from_secs(1));
    assert!(runtime.chat_status(&id).is_err(), "rechecked once the auth file changed");
}
