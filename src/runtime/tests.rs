use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use serde_json::json;

use super::{Catalog, CatalogEntry, Error, Generate, Runtime, StreamEvent, catalog};
use crate::chat::{self, Bundle, Chat};
use crate::config::Kind;
use crate::settings_patch;
use crate::storage::{Name, Stamp};
use crate::support::http::{Answer, Gate, Offline, Routes};
use crate::support::logs;
use crate::support::memory::Memory;
use crate::support::scratch::{self, runtime};
use crate::support::staging::{self, STUB_ACCOUNT, awaited, closed, scalar, sql, test_model_chat, wait_for};
use crate::transcript::Format;
use crate::view::Loading;

#[test]
fn an_open_reads_the_chat_off_the_lock_and_answers_with_an_event() {
    let runtime = runtime();
    let id = runtime.create_chat(false);
    runtime.rename_chat(&id, "Tea").unwrap();
    let database = runtime.storage.connect(Name::Chat(&closed(&runtime, &id))).unwrap();
    database.pragma_update(None, "locking_mode", "EXCLUSIVE").unwrap();
    database.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let events = runtime.stream_events();
    runtime.start_open_chat(&id, 24);
    wait_for(|| runtime.state.reads.load(Ordering::SeqCst) > 0, "the open starts reading the chat");
    let held = runtime.state.shared.try_lock().expect("the read holds no lock");
    drop(database);
    drop(held);
    let StreamEvent::Opened { chat_id: opened, view } =
        awaited(&events, |event| matches!(event, StreamEvent::Opened { .. }))
    else {
        unreachable!()
    };
    assert_eq!(opened, id);
    assert_eq!(view.name, "Tea", "the view arrives ready with the event");
    assert_eq!(runtime.with_chat(&id, |chat| chat.name.clone()).unwrap(), Some("Tea".to_owned()));
}

#[test]
fn the_context_marker_reads_no_record_until_every_branch_has_loaded() {
    let runtime = runtime();
    let id = runtime.create_chat(false);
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

fn closed_with_four_messages() -> (Runtime, String, String, Bundle) {
    let runtime = runtime();
    let values = json!({"description": "Gone soon."});
    runtime.save_library_object(Kind::Persona, None, "Ghost", values.as_object().unwrap()).unwrap();
    let id = runtime.create_chat(false);
    runtime.update_chat_settings(&id, &settings_patch!(persona: Some("Ghost".to_owned()))).unwrap();
    for n in 0..4 {
        runtime.add_message(&id, chat::Role::User, &format!("Message {n}.")).unwrap();
    }
    runtime.flush();
    runtime.close_chat(&id).unwrap();
    let name = runtime.catalog_entry(&id).unwrap().name;
    let whole = runtime.store(&name).open().unwrap();
    (runtime, id, name, whole)
}

#[test]
fn a_chat_shows_its_last_turns_and_loads_the_rest_after() {
    let (runtime, id, _, whole) = closed_with_four_messages();
    let events = runtime.stream_events();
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
    assert_eq!(runtime.with_chat(&id, |chat| chat.turns.to_vec()).unwrap(), whole.turns, "then the rest");
}

#[test]
fn a_chat_still_loading_exports_nothing_and_stops_loading_once_it_closes() {
    let (runtime, id, _, _) = closed_with_four_messages();
    let (_, rest) = runtime.load_chat(&id, false, 1).unwrap();
    let (opening, reader) = rest.expect("more to read");
    let exported = runtime.export_transcript(&id, "Tea", Format::Markdown);
    assert!(matches!(exported, Err(Error::Chat(chat::Error::StillLoading))), "no export until it is in: {exported:?}");
    let message = runtime.with_chat(&id, |chat| chat.turns[0].alternates[0].id).unwrap();
    let itemized = runtime.read_message_itemization(&id, message).map(|_| ());
    assert!(matches!(itemized, Err(Error::Chat(chat::Error::StillLoading))), "nor Itemization: {itemized:?}");
    runtime.close_chat(&id).unwrap();
    runtime.load_rest(&id, opening, reader).unwrap();
    assert!(runtime.with_chat(&id, |_| ()).is_err(), "a load stops once its chat closes");
}

#[test]
fn an_open_waits_for_the_chats_load_to_finish() {
    let (runtime, id, _, whole) = closed_with_four_messages();
    let (_, rest) = runtime.load_chat(&id, false, 1).unwrap();
    let (opening, reader) = rest.expect("more to read");
    let waits = runtime.state.waits.load(Ordering::SeqCst);
    let opened = thread::scope(|scope| {
        let opened = scope.spawn(|| runtime.open_chat(&id).unwrap());
        wait_for(|| runtime.state.waits.load(Ordering::SeqCst) > waits, "the open waits for the load");
        runtime.load_rest(&id, opening, reader).unwrap();
        opened.join().unwrap()
    });
    assert_eq!(*opened.turns, whole.turns);
}

#[test]
fn a_chat_that_fails_to_open_closes_committing_what_is_pending() {
    let (runtime, id, name, _) = closed_with_four_messages();
    let events = runtime.stream_events();
    runtime.delete_preset(Kind::Persona, "Ghost").unwrap();
    sql(&*runtime.storage, &name, "UPDATE turn SET active = 9 WHERE seq = 0", []);
    runtime.start_open_chat(&id, 2);
    let failed = awaited(&events, |event| matches!(event, StreamEvent::LoadFailed { .. }));
    assert!(matches!(failed, StreamEvent::LoadFailed { error: Error::NotLoaded { .. }, .. }), "{failed:?}");
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)), "the chat closes");
    assert_eq!(runtime.saving(), std::slice::from_ref(&id), "with the persona reset it took on opening");
    assert!(runtime.flush().is_empty());
    assert_ne!(runtime.store(&name).listing().unwrap().persona, "Ghost", "committed");
}

#[test]
fn an_open_is_refused_when_a_turn_off_the_path_names_itself_its_parent() {
    let (runtime, id, name, whole) = closed_with_four_messages();
    let count = whole.turns.len();
    let fork = runtime.open_chat(&id).unwrap().turns[count - 2].id;
    runtime.switch_leaf(&id, Some(&crate::chat::Spot::owned(fork))).unwrap();
    runtime.close_chat(&id).unwrap();
    runtime.flush();
    sql(&*runtime.storage, &name, &format!("UPDATE turn SET parent = id WHERE seq = {}", count - 1), []);
    let opened = runtime.open_chat(&id).map(|chat| chat.id);
    let cause = |error: &Error| error.to_string().contains("a turn's parent");
    assert!(matches!(&opened, Err(Error::NotLoaded { source, .. }) if cause(source)), "{opened:?}");
}

#[test]
fn a_chat_whose_path_is_in_takes_its_changes_while_the_branches_load_and_stays_open_when_they_fail() {
    let runtime = runtime();
    let events = runtime.stream_events();
    let id = runtime.create_chat(false);
    let said = |text: &str| runtime.add_message(&id, chat::Role::User, text).unwrap().id;
    let root = said("First.");
    said("Second.");
    let leaf = runtime.with_chat(&id, |chat| chat.leaf().unwrap()).unwrap();
    runtime.switch_leaf(&id, Some(&crate::chat::Spot::owned(root))).unwrap();
    let aside = said("Aside.");
    runtime.switch_leaf(&id, Some(&crate::chat::Spot::owned(leaf))).unwrap();
    let name = closed(&runtime, &id);
    let records = "SELECT count(*) FROM record";
    sql(&*runtime.storage, &name, "INSERT INTO record (data) VALUES ('{}')", []);
    let (_, rest) = runtime.load_chat(&id, false, usize::MAX).unwrap();
    let (opening, reader) = rest.expect("a branch to read");
    let refused = |result: super::Result<()>| matches!(result, Err(Error::Chat(chat::Error::StillLoading)));
    assert!(refused(runtime.switch_leaf(&id, Some(&crate::chat::Spot::owned(root)))), "no branch switch");
    assert!(refused(runtime.read_message_itemization(&id, uuid::Uuid::nil()).map(drop)), "no Itemization");
    assert!(runtime.export_transcript(&id, "Tea", Format::Markdown).is_ok(), "an export");
    said("During.");
    runtime.lock().unswept.insert(id.clone());
    runtime.sweep_open_chats();
    assert_eq!(scalar(&*runtime.storage, &name, records), 1, "the sweep waits for the branches");
    runtime.load_rest(&id, opening, reader).unwrap();
    runtime.sweep_open_chats();
    assert_eq!(scalar(&*runtime.storage, &name, records), 0, "and sweeps once they are in");
    closed(&runtime, &id);
    sql(&*runtime.storage, &name, "UPDATE turn SET active = 9 WHERE id = ?1", [&aside.as_bytes()[..]]);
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
    let runtime = runtime();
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
    let swipe = runtime.prepare_stream(&id, &Generate::Swipe(turn), None).map(drop);
    assert!(matches!(swipe, Err(Error::Chat(chat::Error::StillLoading))), "{swipe:?}");
    assert!(!runtime.with_chat(&id, |chat| chat.streaming).unwrap(), "nothing claimed");
}

#[test]
fn a_delete_refuses_while_the_chat_saves() {
    let runtime = runtime();
    let id = runtime.create_chat(false);
    runtime.rename_chat(&id, "Tea").unwrap();
    runtime.flush();
    let store = runtime.store(&runtime.catalog_entry(&id).unwrap().name);
    let bundle = store.open().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    runtime.lock().generation_stops.insert(id.clone(), Arc::clone(&stop));
    runtime.with_chat(&id, |chat| chat.streaming = true).unwrap();
    for closed in [true, false] {
        {
            let mut shared = runtime.lock();
            if closed {
                shared.closed.insert(id.clone(), Chat::new(None));
            } else {
                shared.writing.push(id.clone());
            }
        }
        assert!(matches!(runtime.delete_chat(&id), Err(Error::ChatSaving)), "closed {closed}");
        assert!(runtime.with_chat(&id, |_| ()).is_ok(), "closed {closed}: still registered");
        assert!(runtime.catalog_entry(&id).is_some(), "closed {closed}: still cataloged");
        assert_eq!(store.open().unwrap(), bundle, "closed {closed}: the file is untouched");
        assert!(!stop.load(Ordering::SeqCst), "closed {closed}: the reply streams on");
        let mut shared = runtime.lock();
        shared.closed.clear();
        shared.writing.clear();
    }
    let unwritten = runtime.create_chat(false);
    runtime.rename_chat(&unwritten, "Coffee").unwrap();
    runtime.close_chat(&unwritten).unwrap();
    assert!(matches!(runtime.delete_chat(&unwritten), Err(Error::ChatSaving)), "closed before its file exists");
}

#[test]
fn a_chat_not_open_is_renamed_in_its_file_unless_it_saves_or_opens() {
    let runtime = runtime();
    let id = runtime.create_chat(false);
    let store = runtime.store(&closed(&runtime, &id));
    let saved = store.open().unwrap();
    let rename = |name: &str| runtime.rename_chat(&id, name);
    runtime.lock().closed.insert(id.clone(), Chat::new(None));
    assert!(matches!(rename("Tea"), Err(Error::ChatSaving)));
    runtime.lock().closed.clear();
    runtime.lock().loading.push(id.clone());
    assert!(matches!(rename("Tea"), Err(Error::ChatOpening)));
    runtime.lock().loading.clear();
    assert_eq!(store.open().unwrap(), saved, "refused, the file is untouched");
    assert_eq!(rename("  Tea \t time ").unwrap(), "Tea time");
    let meta = store.listing().unwrap();
    assert_eq!(meta.name.as_deref(), Some("Tea time"));
    assert_eq!(meta.time_modified, saved.meta.time_modified, "a rename stamps no modified time");
    let entry = runtime.catalog_entry(&id).unwrap();
    assert_eq!((&entry.meta, entry.display_name.as_str()), (&meta, "Tea time"));
    assert_eq!(entry.stamp, store.stamp(), "stamped after the write");
    assert!(runtime.lock().open_chats.is_empty(), "never opened");
    {
        let mut shared = runtime.lock();
        shared.writing.push(id.clone());
        shared.unswept.insert(id.clone());
        shared.cleanups.push(id.clone());
    }
    assert!(runtime.flush().is_empty());
    assert_eq!(runtime.lock().cleanups, std::slice::from_ref(&id), "a sweep waits while a rename writes");
    runtime.lock().writing.clear();
    assert!(runtime.flush().is_empty());
    let shared = runtime.lock();
    assert!(shared.cleanups.is_empty() && !shared.unswept.contains(&id), "swept once the rename is done");
}

#[test]
fn a_refresh_answers_only_the_opening_it_was_started_for_and_drops_a_closed_chats_answer_quietly() {
    let routes = Routes::default();
    let runtime = scratch::prepare_on(&Memory::default(), &routes);
    let (gate, (arrive, arrivals)) = (Gate::default(), mpsc::channel());
    let (held, arrived) = (gate.clone(), AtomicUsize::new(0));
    routes.route("openrouter.ai", move |_, _| {
        let size = [1024, 2048, 4096][arrived.fetch_add(1, Ordering::SeqCst)];
        let _ = arrive.send(());
        held.wait();
        (200, json!({"data": [{"id": "test/model-1", "context_length": size}]}).to_string())
    });
    staging::stage_stub_account(&runtime);
    let closed_chat = || {
        let id = test_model_chat(&runtime, None, json!({"account": STUB_ACCOUNT}));
        closed(&runtime, &id);
        id
    };
    let (dropped, id) = (closed_chat(), closed_chat());
    let events = runtime.stream_events();
    let mark = logs::mark();
    let opened = |id: &str| {
        runtime.open_chat(id).unwrap();
        arrivals.recv_timeout(Duration::from_secs(10)).expect("its fetch arrives");
    };
    opened(&dropped);
    closed(&runtime, &dropped);
    opened(&id);
    closed(&runtime, &id);
    opened(&id);
    gate.open();
    let event = events.recv_timeout(Duration::from_secs(10)).expect("an event arrives");
    assert!(matches!(&event, StreamEvent::Refreshed { chat_id } if *chat_id == id), "{event:?}");
    runtime.wait_idle();
    let reports = logs::reports_since(mark, &id);
    assert!(reports[0].starts_with("WARN "), "{reports:?}");
    assert!(reports[0].contains("learned nothing"), "{reports:?}");
    let size = staging::live_chat(&runtime, &id).state.setting(&runtime.config(), Kind::Connection, "context_size");
    assert_eq!(size.unwrap().value, json!(4096), "the reopening's size, the earlier openings' dropped");
    let quiet = |line: &String| line.contains(&dropped) && line.contains("Dropped");
    assert!(logs::lines_since(mark).iter().any(quiet), "the closed chat's answer was dropped");
    assert_eq!(logs::reports_since(mark, &dropped), Vec::<String>::new());
    assert!(events.try_recv().is_err(), "nothing sent for the earlier openings");
}

#[test]
fn only_a_save_that_can_orphan_rows_has_the_next_sweep_scan_for_them() {
    let runtime = runtime();
    let id = runtime.create_chat(false);
    let said = |text: &str| {
        let turn = runtime.add_message(&id, chat::Role::User, text).unwrap();
        (turn.id, turn.active().unwrap().id)
    };
    let hello = said("Hello.");
    assert!(runtime.flush().is_empty());
    let name = runtime.catalog_entry(&id).unwrap().name;
    let run = |sql: &str| runtime.storage.connect(Name::Chat(&name)).unwrap().execute_batch(sql).unwrap();
    let scalar = |sql: &str| scalar(&*runtime.storage, &name, sql);
    let stale = || run("INSERT INTO record (data) VALUES ('{\"version\":0}')");
    let (records, free) = ("SELECT count(*) FROM record", "PRAGMA freelist_count");
    let marked = || runtime.lock().orphaned.contains(&id);
    stale();
    run("CREATE TABLE junk (data); INSERT INTO junk VALUES (zeroblob(1048576)); DROP TABLE junk;");
    said("Again.");
    assert!(runtime.flush().is_empty());
    assert!(!marked() && scalar(free) > 0, "a save that only appends leaves it unmarked, with free pages to return");
    runtime.sweep_open_chats();
    assert_eq!((scalar(records), scalar(free)), (1, 0), "its sweep returns the free pages and skips the scan");
    runtime.edit_message(&id, hello.0, hello.1, "Goodbye.").unwrap();
    assert!(runtime.flush().is_empty());
    assert!(marked(), "an edit of a saved message marks the chat");
    runtime.sweep_open_chats();
    assert_eq!((scalar(records), marked()), (0, false), "its sweep scans");
    stale();
    runtime.sweep_open_chats();
    assert_eq!(scalar(records), 1, "not again until it is written");
    runtime.edit_message(&id, hello.0, hello.1, "Farewell.").unwrap();
    assert!(runtime.flush().is_empty());
    let streaming = runtime.create_chat(false);
    runtime.with_chat(&streaming, |chat| chat.streaming = true).unwrap();
    runtime.sweep_open_chats();
    assert_eq!(scalar(records), 1, "not while a reply streams");
    runtime.with_chat(&streaming, |chat| chat.streaming = false).unwrap();
    runtime.sweep_open_chats();
    assert_eq!(scalar(records), 0, "swept after the next write, once the reply ends");
}

#[test]
fn a_closed_chat_a_flush_wrote_stays_busy_until_its_sweep() {
    let memory = Memory::default();
    let runtime = Arc::new(Runtime::prepare(memory.storage(), Arc::new(Offline)).unwrap());
    let mut ids = [runtime.create_chat(false), runtime.create_chat(false)];
    ids.sort();
    for id in &ids {
        runtime.with_chat(id, Chat::mark_modified).unwrap();
    }
    assert!(runtime.flush().is_empty());
    for id in &ids {
        runtime.with_chat(id, Chat::mark_modified).unwrap();
        runtime.close_chat(id).unwrap();
    }
    let (first, second) = (ids[0].clone(), runtime.catalog_entry(&ids[1]).unwrap().name);
    let (seen, runtime_seen) = (Arc::new(Mutex::new(None)), Arc::downgrade(&runtime));
    let seeing = Arc::clone(&seen);
    memory.on_connect(move |chat| {
        if let Some(runtime) = runtime_seen.upgrade().filter(|_| chat == second) {
            seeing.lock().unwrap().get_or_insert(runtime.lock().busy(&first));
        }
    });
    runtime.flush();
    assert_eq!(*seen.lock().unwrap(), Some(true), "busy once written, while the next chat is written");
}

#[test]
fn a_flush_leaves_unswept_a_closed_chat_an_open_is_reading() {
    let runtime = Runtime::prepare(Memory::default().storage(), Arc::new(Offline)).unwrap();
    let id = runtime.create_chat(false);
    runtime.with_chat(&id, Chat::mark_modified).unwrap();
    assert!(runtime.flush().is_empty());
    assert!(!runtime.close_chat(&id).unwrap(), "written already, it closes at once");
    runtime.lock().loading.push(id.clone());
    assert!(runtime.flush().is_empty());
    assert!(runtime.lock().unswept.contains(&id), "no sweep starts while its open reads it");
}

#[test]
fn a_clean_close_while_the_chat_is_swept_is_not_saving() {
    let runtime = runtime();
    let id = runtime.create_chat(false);
    runtime.rename_chat(&id, "Tea").unwrap();
    assert!(runtime.flush().is_empty());
    runtime.lock().sweeping.push(id.clone());
    assert!(!runtime.close_chat(&id).unwrap(), "nothing left to write");
    assert!(runtime.saving().is_empty());
}

#[test]
fn a_rescan_keeps_what_was_written_or_deleted_while_it_scanned() {
    let runtime = runtime();
    let saved = |name: &str| {
        let id = runtime.create_chat(false);
        runtime.rename_chat(&id, name).unwrap();
        runtime.close_chat(&id).unwrap();
        assert!(runtime.flush().is_empty());
        id
    };
    let (tea, coffee) = (saved("Tea"), saved("Coffee"));
    let stale = CatalogEntry {
        display_name: "Stale".to_owned(),
        stamp: Stamp::default(),
        ..runtime.catalog_entry(&coffee).unwrap()
    };
    let mut gone = runtime.catalog_entry(&coffee).unwrap();
    (gone.meta.id, gone.name) = ("gone".to_owned(), "gone.db".to_owned());
    let scanned = Catalog::from([(coffee.clone(), stale), ("gone".to_owned(), gone)]);
    catalog::merge(&mut runtime.lock(), &*runtime.storage, scanned);
    let mut listed: Vec<(String, String)> =
        runtime.list_chats().into_iter().map(|entry| (entry.meta.id, entry.display_name)).collect();
    listed.sort();
    let mut expected = vec![(tea, "Tea".to_owned()), (coffee, "Coffee".to_owned())];
    expected.sort();
    assert_eq!(listed, expected, "a chat written meanwhile kept, a stale listing passed over, a deleted one left out");
}

#[test]
fn a_chat_listed_with_its_size_and_modified_time_reads_as_unchanged_whatever_its_mode() {
    let stamp = Stamp { size: 1, modified: Some(std::time::SystemTime::UNIX_EPOCH), mode: 0o100_600 };
    assert!(catalog::unchanged(Stamp { mode: 0o100_644, ..stamp }, stamp), "a mode alone changed");
    assert!(!catalog::unchanged(Stamp { size: 2, ..stamp }, stamp), "a size changed");
}

#[test]
fn a_panicking_stream_ends_its_own_generation_alone_and_the_stop_waits_for_it() {
    let runtime = runtime();
    let events = runtime.stream_events();
    let id = test_model_chat(&runtime, None, json!({}));
    let generation = runtime.prepare_stream(&id, &Generate::Send("Hi.".to_owned()), None).unwrap();
    runtime.spawn_stream(generation, |_, _| panic!("a stream panicked on purpose"));
    let failed = awaited(&events, |event| matches!(event, StreamEvent::Failed { .. }));
    assert!(matches!(&failed, StreamEvent::Failed { chat_id, error: Error::Panicked("stream") } if *chat_id == id));
    assert!(runtime.lock().generation_threads.is_empty(), "the ended stream's thread is let go");
    let generation = runtime.prepare_stream(&id, &Generate::Send("Again.".to_owned()), None).unwrap();
    let tailed = Arc::new(AtomicBool::new(false));
    let tail = Arc::clone(&tailed);
    runtime.spawn_stream(generation, move |runtime, generation| {
        runtime.stream(generation);
        wait_for(|| runtime.stopped.load(Ordering::SeqCst), "the runtime stops");
        tail.store(true, Ordering::SeqCst);
        panic!("a stream panicked after its generation ended");
    });
    awaited(&events, |event| matches!(event, StreamEvent::Failed { .. }));
    let generation = runtime.prepare_stream(&id, &Generate::Send("Once more.".to_owned()), None).unwrap();
    runtime.spawn_stream(generation, |_, _| ());
    runtime.stop();
    assert!(tailed.load(Ordering::SeqCst), "the stop waited for the chat's earlier stream as well");
    assert!(runtime.with_chat(&id, |chat| chat.streaming).unwrap(), "whose panic left the next generation alone");
}

#[test]
fn a_stream_whose_chat_goes_while_it_streams_ends_its_generation_and_forgets_its_abort() {
    let routes = Routes::default();
    let runtime = scratch::prepare_on(&Memory::default(), &routes);
    staging::stage(&runtime, json!({}));
    let gate = Gate::default();
    let held = gate.clone();
    let token = format!("data: {}\n\n", json!({"token": "Partial."}));
    routes.route("127.0.0.1:5001", move |path, _| match path {
        "/api/extra/generate/stream" => Answer::Held(vec![token.clone()], held.clone()),
        _ => Answer::Body(200, "{}".to_owned()),
    });
    let id = staging::brief_koboldcpp_chat(&runtime);
    let events = runtime.stream_events();
    runtime.start_stream(runtime.prepare_stream(&id, &Generate::Send("Hi.".to_owned()), None).unwrap());
    awaited(&events, |event| matches!(event, StreamEvent::Delta { .. }));
    {
        let mut shared = runtime.lock();
        shared.generation_stops[&id].store(true, Ordering::SeqCst);
        shared.open_chats.remove(&id);
    }
    awaited(&events, |event| matches!(event, StreamEvent::Discarded { .. }));
    gate.open();
    let shared = runtime.lock();
    assert!(shared.generation_stops.is_empty() && shared.aborts.is_empty());
}

#[test]
fn a_worker_held_on_a_channel_keeps_the_idle_wait_blocked_until_it_is_released() {
    let runtime = runtime();
    let (release, held) = mpsc::channel::<()>();
    let released = AtomicBool::new(false);
    runtime.spawn_worker("held", move |_| held.recv(), |_, _| {});
    thread::scope(|scope| {
        scope.spawn(|| {
            released.store(true, Ordering::SeqCst);
            release.send(()).unwrap();
        });
        runtime.wait_idle();
        assert!(released.load(Ordering::SeqCst), "the wait returned before the worker was released");
    });
}
