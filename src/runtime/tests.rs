use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use super::{Catalog, CatalogEntry, Error, Runtime, StreamEvent, catalog};
use crate::chat::{self, Chat, Store};
use crate::config::Kind;
use crate::settings_patch;
use crate::support::http::serve;
use crate::support::scratch::runtime;
use crate::support::staging::{self, loopback_openrouter_config, test_model_chat};
use crate::transcript::{Format, Include};
use crate::view::Loading;

const PROVIDERS: &str = r#"{"data":[{"slug":"chutes","name":"Chutes"}]}"#;

fn loopback_runtime(name: &str, port: u16) -> Runtime {
    let runtime = runtime(name);
    runtime.lock().config = loopback_openrouter_config(&runtime, port);
    runtime
}

#[test]
fn an_open_reads_and_parses_the_chat_off_the_lock_and_answers_with_an_event() {
    let runtime = runtime("off-lock");
    let id = runtime.create_chat(None);
    runtime.rename_chat(&id, "Tea").unwrap();
    runtime.close_chat(&id).unwrap();
    assert!(runtime.flush().is_empty());
    let database = rusqlite::Connection::open(runtime.catalog_entry(&id).unwrap().path).unwrap();
    database.pragma_update(None, "locking_mode", "EXCLUSIVE").unwrap();
    database.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let events = runtime.stream_events();
    let (reads, loads) = (chat::READS.load(Ordering::SeqCst), chat::LOADS.load(Ordering::SeqCst));
    runtime.start_open_chat(&id, 24);
    let deadline = Instant::now() + Duration::from_secs(10);
    while chat::READS.load(Ordering::SeqCst) == reads {
        assert!(Instant::now() < deadline, "the open never began its read");
        thread::sleep(Duration::from_millis(2));
    }
    let held = runtime.state.shared.try_lock().expect("the read holds no lock");
    assert_eq!(chat::LOADS.load(Ordering::SeqCst), loads, "the read waits on the locked file");
    drop(database);
    let deadline = Instant::now() + Duration::from_secs(10);
    while chat::LOADS.load(Ordering::SeqCst) == loads {
        assert!(Instant::now() < deadline, "the parse never ended while the lock was held");
        thread::sleep(Duration::from_millis(2));
    }
    drop(held);
    let (opened, view) = loop {
        match events.recv_timeout(Duration::from_secs(10)).expect("the open answers") {
            StreamEvent::Opened { chat_id, view } => break (chat_id, view),
            _ => continue,
        }
    };
    assert_eq!(opened, id);
    assert_eq!(view.name.as_deref(), Some("Tea"), "the view arrives ready with the event");
    assert_eq!(runtime.with_chat(&id, |chat| chat.name.clone()).unwrap(), Some("Tea".to_owned()));
}

fn awaited(events: &std::sync::mpsc::Receiver<StreamEvent>, done: impl Fn(&StreamEvent) -> bool) -> StreamEvent {
    loop {
        let event = events.recv_timeout(Duration::from_secs(10)).expect("the event arrives");
        if done(&event) {
            return event;
        }
    }
}

#[test]
fn the_context_marker_reads_no_record_until_every_branch_has_loaded() {
    let runtime = runtime("marker-loading");
    let id = runtime.create_chat(None);
    for n in 0..3 {
        staging::add_user_turn(&runtime, &id, &format!("Message {n}."));
    }
    staging::add_model_turn(&runtime, &id, "Reply.");
    assert!(runtime.flush().is_empty());
    runtime.close_chat(&id).unwrap();
    let (_, rest) = runtime.load_chat(&id, false, 1).unwrap();
    let (opening, reader) = rest.expect("more to read");
    let read = |runtime: &Runtime| runtime.with_chat(&id, |chat| chat.context_marker.is_some()).unwrap();
    assert_eq!((runtime.context_marker(&id), read(&runtime)), (None, false), "nothing read while it loads");
    runtime.load_rest(&id, opening, reader).unwrap();
    runtime.context_marker(&id);
    assert!(read(&runtime), "the latest reply's record once it is in");
}

#[test]
fn a_chat_shows_its_last_turns_and_loads_the_rest_after_or_closes_committing_what_is_pending() {
    let runtime = runtime("in-parts");
    let events = runtime.stream_events();
    let values = json!({"description": "Gone soon."});
    runtime.save_library_object(Kind::Persona, None, "Ghost", values.as_object().unwrap()).unwrap();
    let id = runtime.create_chat(None);
    runtime.update_chat_settings(&id, &settings_patch!(persona: Some("Ghost".to_owned()))).unwrap();
    for n in 0..4 {
        runtime.add_message(&id, chat::Role::User, &format!("Message {n}.")).unwrap();
    }
    runtime.flush();
    runtime.close_chat(&id).unwrap();
    let path = runtime.catalog_entry(&id).unwrap().path;
    let whole = Store::new(&path).open().unwrap();
    let count = whole.turns.len();
    runtime.start_open_chat(&id, 2);
    let StreamEvent::Opened { view, .. } = awaited(&events, |event| matches!(event, StreamEvent::Opened { .. })) else {
        unreachable!()
    };
    let indices: Vec<usize> = view.turns.iter().map(|turn| turn.index as usize).collect();
    assert_eq!(
        (indices, view.above, view.loading),
        (vec![count - 2, count - 1], count - 2, Some(Loading::Path(2, count))),
        "the screen's turns first, numbered from the stored path length"
    );
    let loaded = |runtime: &Runtime| runtime.with_chat(&id, |chat| chat.unloaded.is_none()).unwrap();
    awaited(&events, |event| matches!(event, StreamEvent::Loaded { .. }) && loaded(&runtime));
    assert_eq!(runtime.with_chat(&id, |chat| chat.to_bundle().turns).unwrap(), whole.turns, "then the rest");
    runtime.close_chat(&id).unwrap();
    let (_, rest) = runtime.load_chat(&id, false, 1).unwrap();
    let (opening, reader) = rest.expect("more to read");
    let exported =
        runtime.export_transcript(&id, "Tea", Format::PlainText, Include::default(), &path.with_extension("txt"));
    assert!(matches!(exported, Err(Error::Chat(chat::Error::StillLoading))), "no export until it is in: {exported:?}");
    let message = runtime.with_chat(&id, |chat| chat.turns[0].alternates[0].id()).unwrap();
    let itemized = runtime.read_message_itemization(&id, message).map(|_| ());
    assert!(matches!(itemized, Err(Error::Chat(chat::Error::StillLoading))), "nor Itemization: {itemized:?}");
    runtime.close_chat(&id).unwrap();
    runtime.load_rest(&id, opening, reader).unwrap();
    assert!(runtime.with_chat(&id, |_| ()).is_err(), "a load stops once its chat closes");
    let (_, rest) = runtime.load_chat(&id, false, 1).unwrap();
    let (opening, reader) = rest.expect("more to read");
    let opened = thread::scope(|scope| {
        let opened = scope.spawn(|| runtime.open_chat(&id).unwrap());
        thread::sleep(Duration::from_millis(50));
        runtime.load_rest(&id, opening, reader).unwrap();
        opened.join().unwrap()
    });
    assert_eq!(opened.to_bundle().turns, whole.turns, "an open waits for the chat's load to finish");
    runtime.close_chat(&id).unwrap();
    runtime.delete_preset(Kind::Persona, "Ghost").unwrap();
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection.execute("UPDATE turn SET active = 9 WHERE seq = 0", []).unwrap();
    drop(connection);
    runtime.start_open_chat(&id, 2);
    let failed = awaited(&events, |event| matches!(event, StreamEvent::LoadFailed { .. }));
    assert!(matches!(failed, StreamEvent::LoadFailed { error: Error::NotLoaded { .. }, .. }), "{failed:?}");
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)), "the chat closes");
    assert_eq!(runtime.saving(), std::slice::from_ref(&id), "with the persona rewrite it took on opening");
    assert!(runtime.flush().is_empty());
    assert_ne!(Store::new(&path).listing().unwrap().persona, "Ghost", "committed");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection.execute("UPDATE turn SET active = 0 WHERE seq = 0", []).unwrap();
    drop(connection);
    let fork = runtime.open_chat(&id).unwrap().turns[count - 2].id;
    runtime.switch_leaf(&id, Some(&crate::chat::Spot::owned(fork))).unwrap();
    runtime.close_chat(&id).unwrap();
    runtime.flush();
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection.execute(&format!("UPDATE turn SET parent = id WHERE seq = {}", count - 1), []).unwrap();
    drop(connection);
    let opened = runtime.open_chat(&id).map(|chat| chat.id);
    let cause = |error: &Error| error.to_string().contains("a turn's parent");
    assert!(matches!(&opened, Err(Error::NotLoaded { source, .. }) if cause(source)), "{opened:?}");
}

#[test]
fn a_chat_whose_path_is_in_takes_its_changes_while_the_branches_load_and_stays_open_when_they_fail() {
    let runtime = runtime("branches");
    let events = runtime.stream_events();
    let id = runtime.create_chat(None);
    let said = |text: &str| runtime.add_message(&id, chat::Role::User, text).unwrap().id;
    let root = said("First.");
    said("Second.");
    let leaf = runtime.with_chat(&id, |chat| chat.leaf().unwrap()).unwrap();
    runtime.switch_leaf(&id, Some(&crate::chat::Spot::owned(root))).unwrap();
    let aside = said("Aside.");
    runtime.switch_leaf(&id, Some(&crate::chat::Spot::owned(leaf))).unwrap();
    runtime.close_chat(&id).unwrap();
    assert!(runtime.flush().is_empty());
    let path = runtime.catalog_entry(&id).unwrap().path;
    let records = || -> i64 {
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.query_row("SELECT count(*) FROM record", [], |row| row.get(0)).unwrap()
    };
    let (_, rest) = runtime.load_chat(&id, false, usize::MAX).unwrap();
    let (opening, reader) = rest.expect("a branch to read");
    let refused = |result: super::Result<()>| matches!(result, Err(Error::Chat(chat::Error::StillLoading)));
    assert!(refused(runtime.switch_leaf(&id, Some(&crate::chat::Spot::owned(root)))), "no branch switch");
    assert!(refused(runtime.read_message_itemization(&id, uuid::Uuid::nil()).map(drop)), "no Itemization");
    let text = path.with_extension("txt");
    assert!(runtime.export_transcript(&id, "Tea", Format::PlainText, Include::default(), &text).is_ok(), "an export");
    said("During.");
    assert!(runtime.flush().is_empty());
    rusqlite::Connection::open(&path).unwrap().execute("INSERT INTO record (data) VALUES ('{}')", []).unwrap();
    runtime.sweep_open_chats();
    assert_eq!(records(), 1, "the sweep waits for the branches");
    runtime.load_rest(&id, opening, reader).unwrap();
    runtime.sweep_open_chats();
    assert_eq!(records(), 0, "and sweeps once they are in");
    runtime.close_chat(&id).unwrap();
    assert!(runtime.flush().is_empty());
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection.execute("UPDATE turn SET active = 9 WHERE id = ?1", [&aside.as_bytes()[..]]).unwrap();
    drop(connection);
    let (_, rest) = runtime.load_chat(&id, false, usize::MAX).unwrap();
    let (opening, reader) = rest.expect("a branch to read");
    runtime.start_load(id.clone(), opening, reader);
    let StreamEvent::BranchesFailed { error, .. } =
        awaited(&events, |event| matches!(event, StreamEvent::BranchesFailed { .. }))
    else {
        unreachable!()
    };
    assert!(error.to_string().ends_with("an active message is not valid."), "{error}");
    let added = runtime.add_message(&id, chat::Role::User, "After.").map(drop);
    assert!(refused(added), "the chat stays open, taking no change");
    assert!(runtime.close_chat(&id).is_ok() && runtime.with_chat(&id, |_| ()).is_err(), "until it is closed");
}

#[test]
fn a_swipe_is_refused_up_front_while_a_link_starting_at_its_turn_reads_through_unloaded_turns() {
    let runtime = runtime("swipe-loading");
    let id = test_model_chat(&runtime, None, json!({}));
    let first = runtime.add_message(&id, chat::Role::User, "First.").unwrap().id;
    let turn = runtime.add_message(&id, chat::Role::Assistant, "Second.").unwrap().id;
    runtime.add_message(&id, chat::Role::User, "Third.").unwrap();
    runtime.branch(&id, &super::Branching::Delete(vec![first])).unwrap();
    runtime.switch_leaf(&id, Some(&crate::chat::Spot::owned(turn))).unwrap();
    runtime.close_chat(&id).unwrap();
    assert!(runtime.flush().is_empty());
    let (_, rest) = runtime.load_chat(&id, false, usize::MAX).unwrap();
    let (_opening, _reader) = rest.expect("a branch to read");
    let swipe = runtime.prepare_chat_swipe(&id, turn).map(drop);
    assert!(matches!(swipe, Err(Error::Chat(chat::Error::StillLoading))), "{swipe:?}");
    assert!(!runtime.with_chat(&id, |chat| chat.streaming).unwrap(), "nothing claimed");
}

#[test]
fn a_delete_refuses_while_the_chat_saves() {
    let runtime = runtime("saving");
    let id = runtime.create_chat(None);
    runtime.rename_chat(&id, "Tea").unwrap();
    runtime.flush();
    let path = runtime.catalog_entry(&id).unwrap().path;
    let bundle = Store::new(&path).open().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    runtime.lock().generation_stops.insert(id.clone(), Arc::clone(&stop));
    runtime.with_chat(&id, |chat| chat.streaming = true).unwrap();
    for closed in [true, false] {
        {
            let mut shared = runtime.lock();
            match closed {
                true => drop(shared.closed.insert(id.clone(), Chat::new(None))),
                false => shared.writing.push(id.clone()),
            }
        }
        assert!(matches!(runtime.delete_chat(&id), Err(Error::ChatSaving)), "closed {closed}");
        assert!(runtime.with_chat(&id, |_| ()).is_ok(), "closed {closed}: still registered");
        assert!(runtime.catalog_entry(&id).is_some(), "closed {closed}: still cataloged");
        assert_eq!(Store::new(&path).open().unwrap(), bundle, "closed {closed}: the file is untouched");
        assert!(!stop.load(Ordering::SeqCst), "closed {closed}: the reply streams on");
        let mut shared = runtime.lock();
        shared.closed.clear();
        shared.writing.clear();
    }
    let unwritten = runtime.create_chat(None);
    runtime.rename_chat(&unwritten, "Coffee").unwrap();
    runtime.close_chat(&unwritten).unwrap();
    assert!(matches!(runtime.delete_chat(&unwritten), Err(Error::ChatSaving)), "closed before its file exists");
}

#[test]
fn a_chat_not_open_is_renamed_in_its_file_unless_it_saves_or_opens() {
    let runtime = runtime("rename-listed");
    runtime.save_library_object(Kind::Persona, None, "Ada", &serde_json::Map::new()).unwrap();
    let id = runtime.create_chat(None);
    runtime.update_chat_settings(&id, &settings_patch!(persona: Some("Ada".to_owned()))).unwrap();
    runtime.close_chat(&id).unwrap();
    assert!(runtime.flush().is_empty());
    let path = runtime.catalog_entry(&id).unwrap().path;
    let saved = Store::new(&path).open().unwrap();
    runtime.rename_preset(Kind::Persona, "Ada", "Eve").unwrap();
    let rename = |name: &str| runtime.rename_chat(&id, name);
    runtime.lock().closed.insert(id.clone(), Chat::new(None));
    assert!(matches!(rename("Tea"), Err(Error::ChatSaving)));
    runtime.lock().closed.clear();
    runtime.lock().loading.push(id.clone());
    assert!(matches!(rename("Tea"), Err(Error::ChatOpening)));
    runtime.lock().loading.clear();
    assert_eq!(Store::new(&path).open().unwrap(), saved, "refused, the file is untouched");
    assert_eq!(rename("  Tea \t time ").unwrap(), "Tea time");
    let meta = Store::new(&path).listing().unwrap();
    assert_eq!(meta.name.as_deref(), Some("Tea time"));
    assert!(meta.time_modified > saved.meta.time_modified && meta.time_saved == meta.time_modified, "{meta:?}");
    let entry = runtime.catalog_entry(&id).unwrap();
    assert_eq!((&entry.meta, entry.display_name.as_str()), (&meta, "Tea time"));
    assert_eq!((entry.file_size, entry.modified), catalog::stamp(&path), "stamped after the write");
    assert!(runtime.lock().registered_chats.is_empty(), "never opened");
    assert_eq!(runtime.lock().rewrites[0].label, "Tea time", "a queued rewrite names the chat anew");
    {
        let mut shared = runtime.lock();
        shared.writing.push(id.clone());
        shared.unswept.insert(id.clone());
        shared.cleanups.push(id.clone());
    }
    assert!(runtime.flush().is_empty());
    assert_eq!(Store::new(&path).listing().unwrap().persona, "Ada", "a rewrite waits while a rename writes");
    assert_eq!(runtime.lock().cleanups, std::slice::from_ref(&id), "and so does a sweep");
    runtime.lock().writing.clear();
    assert!(runtime.flush().is_empty());
    let meta = Store::new(&path).listing().unwrap();
    assert_eq!((meta.persona.as_str(), meta.name.as_deref()), ("Eve", Some("Tea time")), "then keeps the name");
    let shared = runtime.lock();
    assert!(shared.cleanups.is_empty() && !shared.unswept.contains(&id), "swept once the rename is done");
}

#[test]
fn a_chat_reopened_mid_fetch_records_no_provider_names() {
    let runtime: Arc<OnceLock<Runtime>> = Arc::default();
    let chat_id: Arc<OnceLock<String>> = Arc::default();
    let (reopener, id_cell) = (Arc::clone(&runtime), Arc::clone(&chat_id));
    let listings = AtomicUsize::new(0);
    let (port, _) = serve(move |path, _| {
        if path != "/api/v1/providers" {
            return (500, String::new());
        }
        match listings.fetch_add(1, Ordering::SeqCst) {
            0 => {
                let (runtime, id) = (reopener.get().unwrap(), id_cell.get().unwrap());
                runtime.close_chat(id).unwrap();
                runtime.flush();
                runtime.open_chat(id).unwrap();
                (200, PROVIDERS.to_owned())
            }
            1 => (500, String::new()),
            _ => (200, PROVIDERS.to_owned()),
        }
    });
    let runtime = runtime.get_or_init(|| loopback_runtime("names-reopened", port));
    let id = test_model_chat(runtime, None, json!({}));
    chat_id.set(id.clone()).unwrap();
    let events = runtime.stream_events();
    runtime.refresh_chat_connection_metadata(&id).unwrap();
    let event = events.iter().find(|event| !matches!(event, StreamEvent::Saved { .. })).unwrap();
    assert!(matches!(event, StreamEvent::Refreshed { chat_id } if chat_id == id));
    assert!(runtime.model_provider_names_missing());
    runtime.refresh_chat_connection_metadata(&id).unwrap();
    let names = runtime.lock().providers.model_provider_names.clone();
    assert_eq!(names, HashMap::from([("chutes".to_owned(), "Chutes".to_owned())]));
}

#[test]
fn only_a_save_that_can_orphan_rows_has_the_next_sweep_scan_for_them() {
    let runtime = runtime("written");
    let id = runtime.create_chat(None);
    let said = |text: &str| {
        let turn = runtime.add_message(&id, chat::Role::User, text).unwrap();
        (turn.id, turn.active().unwrap().id())
    };
    let hello = said("Hello.");
    assert!(runtime.flush().is_empty());
    let path = runtime.catalog_entry(&id).unwrap().path;
    let run = |sql: &str| rusqlite::Connection::open(&path).unwrap().execute_batch(sql).unwrap();
    let count =
        |sql: &str| -> i64 { rusqlite::Connection::open(&path).unwrap().query_row(sql, [], |row| row.get(0)).unwrap() };
    let stale = || run("INSERT INTO record (data) VALUES ('{\"version\":0}')");
    let (records, free) = ("SELECT count(*) FROM record", "PRAGMA freelist_count");
    let marked = || runtime.lock().orphaned.contains(&id);
    stale();
    run("CREATE TABLE junk (data); INSERT INTO junk VALUES (zeroblob(1048576)); DROP TABLE junk;");
    said("Again.");
    assert!(runtime.flush().is_empty());
    assert!(
        !marked() && count(free) > 0,
        "a save that only appends leaves the chat unmarked, with free pages to return"
    );
    runtime.sweep_open_chats();
    assert_eq!((count(records), count(free)), (1, 0), "its sweep returns the free pages and skips the scan");
    runtime.edit_message(&id, hello.0, hello.1, "Goodbye.").unwrap();
    assert!(runtime.flush().is_empty());
    assert!(marked(), "an edit of a saved message marks the chat");
    runtime.sweep_open_chats();
    assert_eq!((count(records), marked()), (0, false), "its sweep scans");
    stale();
    runtime.sweep_open_chats();
    assert_eq!(count(records), 1, "not again until it is written");
    runtime.edit_message(&id, hello.0, hello.1, "Farewell.").unwrap();
    assert!(runtime.flush().is_empty());
    let streaming = runtime.create_chat(None);
    runtime.with_chat(&streaming, |chat| chat.streaming = true).unwrap();
    runtime.sweep_open_chats();
    assert_eq!(count(records), 1, "not while a reply streams");
    runtime.with_chat(&streaming, |chat| chat.streaming = false).unwrap();
    runtime.sweep_open_chats();
    assert_eq!(count(records), 0, "swept after the next write, once the reply ends");
}

#[test]
fn a_settings_change_keeps_the_chats_tally() {
    let read = |count: usize| {
        let runtime = runtime(&format!("tally-{count}"));
        let id = runtime.create_chat(None);
        for _ in 0..count {
            runtime.add_message(&id, chat::Role::User, "Hi.").unwrap();
        }
        assert!(runtime.flush().is_empty());
        runtime.with_chat(&id, |chat| chat.meta()).unwrap();
        let before = chat::READ_TURNS.with(std::cell::Cell::get);
        runtime.update_chat_settings(&id, &chat::SettingsPatch::default()).unwrap();
        runtime.with_chat(&id, |chat| chat.meta()).unwrap();
        chat::READ_TURNS.with(std::cell::Cell::get) - before
    };
    assert_eq!(
        read(20),
        read(200),
        "the names after a settings change read as many turns in a short chat as in a long one"
    );
}

#[test]
fn a_clean_close_while_the_chat_is_swept_is_not_saving() {
    let runtime = runtime("close");
    let id = runtime.create_chat(None);
    runtime.rename_chat(&id, "Tea").unwrap();
    assert!(runtime.flush().is_empty());
    runtime.lock().sweeping.push(id.clone());
    assert!(!runtime.close_chat(&id).unwrap(), "nothing left to write");
    assert!(runtime.saving().is_empty());
}

#[test]
fn a_rescan_keeps_what_was_written_or_deleted_while_it_scanned() {
    let runtime = runtime("rescan-merge");
    let saved = |name: &str| {
        let id = runtime.create_chat(None);
        runtime.rename_chat(&id, name).unwrap();
        runtime.close_chat(&id).unwrap();
        assert!(runtime.flush().is_empty());
        id
    };
    let (tea, coffee) = (saved("Tea"), saved("Coffee"));
    let stale =
        CatalogEntry { display_name: "Stale".to_owned(), file_size: 0, ..runtime.catalog_entry(&coffee).unwrap() };
    let mut gone = runtime.catalog_entry(&coffee).unwrap();
    (gone.meta.id, gone.path) = ("gone".to_owned(), runtime.paths.chats_dir.join("gone.db"));
    let scanned = Catalog::from([(coffee.clone(), stale), ("gone".to_owned(), gone)]);
    catalog::merge(&mut runtime.lock(), scanned);
    let mut listed: Vec<(String, String)> =
        runtime.list_chats().into_iter().map(|entry| (entry.meta.id, entry.display_name)).collect();
    listed.sort();
    let mut expected = vec![(tea, "Tea".to_owned()), (coffee, "Coffee".to_owned())];
    expected.sort();
    assert_eq!(listed, expected, "a chat written meanwhile kept, a stale listing passed over, a deleted one left out");
}

#[test]
fn a_panicking_stream_ends_its_own_generation_alone_and_the_stop_waits_for_it() {
    let runtime = loopback_runtime("stream-panic", serve(|_, _| (500, String::new())).0);
    let events = runtime.stream_events();
    let id = test_model_chat(&runtime, None, json!({}));
    let generation = runtime.prepare_chat_send(&id, "Hi.").unwrap();
    runtime.spawn_stream(generation, |_, _| panic!("a stream panicked on purpose"));
    let failed = awaited(&events, |event| matches!(event, StreamEvent::Failed { .. }));
    assert!(matches!(&failed, StreamEvent::Failed { chat_id, error: Error::Panicked("stream") } if *chat_id == id));
    assert!(runtime.lock().generation_threads.is_empty(), "the ended stream's thread is let go");
    let generation = runtime.prepare_chat_send(&id, "Again.").unwrap();
    let tailed = Arc::new(AtomicBool::new(false));
    let tail = Arc::clone(&tailed);
    runtime.spawn_stream(generation, move |runtime, generation| {
        runtime.stream(generation);
        thread::sleep(Duration::from_millis(50));
        tail.store(true, Ordering::SeqCst);
        panic!("a stream panicked after its generation ended");
    });
    awaited(&events, |event| matches!(event, StreamEvent::Failed { .. }));
    let generation = runtime.prepare_chat_send(&id, "Once more.").unwrap();
    runtime.spawn_stream(generation, |_, _| ());
    runtime.stop();
    assert!(tailed.load(Ordering::SeqCst), "the stop waited for the chat's earlier stream as well");
    assert!(runtime.with_chat(&id, |chat| chat.streaming).unwrap(), "whose panic left the next generation alone");
}
