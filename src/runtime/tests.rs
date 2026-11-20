use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde_json::json;
use uuid::Uuid;

use super::{Catalog, CatalogEntry, Error, Generate, Runtime, StreamEvent, catalog};
use crate::chat::{self, Bundle, Chat, Named, Store};
use crate::config::Kind;
use crate::provider::openrouter;
use crate::settings_patch;
use crate::storage::{Name, Stamp};
use crate::support::http::{Answer, Gate, Offline, Requests, Routes, received};
use crate::support::json::map;
use crate::support::logs;
use crate::support::memory::Memory;
use crate::support::scratch::{self, runtime};
use crate::support::staging::{self, STUB_ACCOUNT, awaited, closed, scalar, sql, test_model_chat};
use crate::transcript::Format;
use crate::view::Loading;

#[test]
fn an_open_reads_the_chat_off_the_lock_and_answers_with_an_event() {
    let (memory, runtime) = scratch::prepared();
    let id = runtime.create_chat(false);
    runtime.rename_chat(&id, "Tea").unwrap();
    let name = closed(&runtime, &id);
    let gate = Gate::default();
    let (reading, read) = mpsc::channel();
    let opened = gate.clone();
    memory.on_connect(move |chat| {
        if chat == name {
            let _ = reading.send(());
            opened.wait();
        }
    });
    let events = staging::stream_events(&runtime);
    runtime.start_open_chat(&id, 24);
    read.recv_timeout(Duration::from_secs(10)).expect("the open reads the chat");
    drop(runtime.state.shared.try_lock().expect("the read holds no lock"));
    gate.open();
    let StreamEvent::Opened { chat_id: opened, view } =
        awaited(&events, |event| matches!(event, StreamEvent::Opened { .. }))
    else {
        unreachable!()
    };
    assert_eq!((opened, view.name.as_str()), (id, "Tea"), "the view arrives ready with the event");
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
    let events = staging::stream_events(&runtime);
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
    runtime.start_load(id.clone(), opening, reader);
    assert_eq!(*runtime.open_chat(&id).unwrap().turns, whole.turns);
}

#[test]
fn a_chat_that_fails_to_open_closes_committing_what_is_pending() {
    let (runtime, id, name, _) = closed_with_four_messages();
    let events = staging::stream_events(&runtime);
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

struct Branchy {
    runtime: Runtime,
    id: String,
    name: String,
    root: Uuid,
    aside: Uuid,
}

fn branchy() -> Branchy {
    let runtime = runtime();
    let id = runtime.create_chat(false);
    let said = |text: &str| runtime.add_message(&id, chat::Role::User, text).unwrap().id;
    let root = said("First.");
    said("Second.");
    let leaf = runtime.with_chat(&id, |chat| chat.leaf().unwrap()).unwrap();
    runtime.switch_leaf(&id, Some(&crate::chat::Spot::owned(root))).unwrap();
    let aside = said("Aside.");
    runtime.switch_leaf(&id, Some(&crate::chat::Spot::owned(leaf))).unwrap();
    let name = closed(&runtime, &id);
    Branchy { runtime, id, name, root, aside }
}

fn still_loading(result: &super::Result<()>) -> bool {
    matches!(result, Err(Error::Chat(chat::Error::StillLoading)))
}

#[test]
fn a_chat_whose_branches_load_refuses_a_branch_switch_and_an_itemization_but_exports() {
    let Branchy { runtime, id, root, .. } = branchy();
    runtime.load_chat(&id, false, usize::MAX).unwrap();
    assert!(still_loading(&runtime.switch_leaf(&id, Some(&crate::chat::Spot::owned(root)))), "no branch switch");
    assert!(still_loading(&runtime.read_message_itemization(&id, uuid::Uuid::nil()).map(drop)), "no Itemization");
    assert!(runtime.export_transcript(&id, "Tea", Format::Markdown).is_ok(), "an export");
}

#[test]
fn a_chats_sweep_waits_for_its_branches_and_sweeps_once_they_are_in() {
    let Branchy { runtime, id, name, .. } = branchy();
    sql(&*runtime.storage, &name, "INSERT INTO record (data) VALUES ('{}')", []);
    let (_, rest) = runtime.load_chat(&id, false, usize::MAX).unwrap();
    let (opening, reader) = rest.expect("a branch to read");
    runtime.add_message(&id, chat::Role::User, "During.").unwrap();
    runtime.lock().unswept.insert(id.clone());
    runtime.sweep_open_chats();
    assert_eq!(scalar(&*runtime.storage, &name, "SELECT count(*) FROM record"), 1, "the sweep waits for the branches");
    runtime.load_rest(&id, opening, reader).unwrap();
    runtime.sweep_open_chats();
    assert_eq!(scalar(&*runtime.storage, &name, "SELECT count(*) FROM record"), 0, "and sweeps once they are in");
}

#[test]
fn a_chat_whose_branches_fail_stays_open_taking_no_change_until_it_is_closed() {
    let Branchy { runtime, id, name, aside, .. } = branchy();
    let events = staging::stream_events(&runtime);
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
    assert!(still_loading(&runtime.add_message(&id, chat::Role::User, "After.").map(drop)), "taking no change");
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
fn a_delete_refuses_while_the_chat_saves_leaving_it_as_it_was() {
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
}

#[test]
fn a_chat_closed_before_its_file_exists_refuses_a_delete() {
    let runtime = runtime();
    let unwritten = runtime.create_chat(false);
    runtime.rename_chat(&unwritten, "Coffee").unwrap();
    runtime.close_chat(&unwritten).unwrap();
    assert!(matches!(runtime.delete_chat(&unwritten), Err(Error::ChatSaving)));
}

fn closed_tea() -> (Runtime, String, Store, Bundle) {
    let runtime = runtime();
    let id = runtime.create_chat(false);
    let store = runtime.store(&closed(&runtime, &id));
    let saved = store.open().unwrap();
    (runtime, id, store, saved)
}

#[test]
fn a_chat_not_open_is_refused_a_rename_while_it_saves_or_opens() {
    let (runtime, id, store, saved) = closed_tea();
    runtime.lock().closed.insert(id.clone(), Chat::new(None));
    assert!(matches!(runtime.rename_chat(&id, "Tea"), Err(Error::ChatSaving)));
    runtime.lock().closed.clear();
    runtime.lock().loading.push(id.clone());
    assert!(matches!(runtime.rename_chat(&id, "Tea"), Err(Error::ChatOpening)));
    assert_eq!(store.open().unwrap(), saved, "refused, the file is untouched");
}

#[test]
fn a_chat_not_open_is_renamed_in_its_file_without_a_modified_time_and_listed_by_its_new_stamp() {
    let (runtime, id, store, saved) = closed_tea();
    let renamed = runtime.rename_chat(&id, "  Tea \t time ").unwrap();
    let meta = store.listing().unwrap();
    assert_eq!(
        (renamed.as_str(), meta.name.as_deref(), meta.time_modified),
        ("Tea time", Some("Tea time"), saved.meta.time_modified)
    );
    let entry = runtime.catalog_entry(&id).unwrap();
    assert_eq!((&entry.meta, entry.display_name.as_str(), entry.stamp), (&meta, "Tea time", store.stamp()));
    assert!(runtime.lock().open_chats.is_empty(), "never opened");
}

#[test]
fn a_sweep_waits_while_a_rename_writes_and_sweeps_once_it_is_done() {
    let (runtime, id, _, _) = closed_tea();
    {
        let mut shared = runtime.lock();
        shared.writing.push(id.clone());
        shared.unswept.insert(id.clone());
        shared.cleanups.push(id.clone());
    }
    runtime.flush();
    assert_eq!(runtime.lock().cleanups, std::slice::from_ref(&id), "a sweep waits while a rename writes");
    runtime.lock().writing.clear();
    runtime.flush();
    let shared = runtime.lock();
    assert!(shared.cleanups.is_empty() && !shared.unswept.contains(&id), "swept once the rename is done");
}

struct Refreshed {
    runtime: Runtime,
    id: String,
    dropped: String,
    events: mpsc::Receiver<StreamEvent>,
    mark: usize,
}

fn refreshed() -> Refreshed {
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
    let events = staging::stream_events(&runtime);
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
    Refreshed { runtime, id, dropped, events, mark }
}

#[test]
fn a_refresh_answers_only_the_opening_it_was_started_for() {
    let Refreshed { runtime, id, events, .. } = refreshed();
    let event = events.recv_timeout(Duration::from_secs(10)).expect("an event arrives");
    assert!(matches!(&event, StreamEvent::Refreshed { chat_id } if *chat_id == id), "{event:?}");
    runtime.wait_idle();
    let size = staging::live_chat(&runtime, &id).state.setting(&runtime.config(), Kind::Connection, "context_size");
    assert_eq!(size.unwrap().value, json!(4096), "the reopening's size, the earlier openings' dropped");
    assert!(events.try_recv().is_err(), "nothing sent for the earlier openings");
}

#[test]
fn a_fetched_context_size_lands_only_while_the_chat_still_wants_one() {
    let (routes, gate, (arrive, arrived)) = (Routes::default(), Gate::default(), mpsc::channel());
    let held = gate.clone();
    routes.route("openrouter.ai", move |_, _| {
        let _ = arrive.send(());
        held.wait();
        (200, json!({"data": [{"id": "test/model-1", "context_length": 4096}]}).to_string())
    });
    let runtime = scratch::prepare_on(&Memory::default(), &routes);
    staging::stage_stub_account(&runtime);
    let id = test_model_chat(&runtime, None, json!({"account": STUB_ACCOUNT}));
    closed(&runtime, &id);
    runtime.open_chat(&id).unwrap();
    arrived.recv_timeout(Duration::from_secs(10)).expect("its fetch arrives");
    staging::set_connection(&runtime, &id, json!({"context_size": 8192}));
    gate.open();
    runtime.wait_idle();
    let size = staging::live_chat(&runtime, &id).state.setting(&runtime.config(), Kind::Connection, "context_size");
    assert_eq!(size.unwrap().value, json!(8192), "the size set while the fetch ran is kept");
}

#[test]
fn a_refresh_for_an_earlier_opening_is_warned_of_as_learning_nothing() {
    let Refreshed { runtime, id, mark, .. } = refreshed();
    runtime.wait_idle();
    let reports = logs::reports_since(mark, &id);
    assert!(reports[0].starts_with("WARN ") && reports[0].contains("learned nothing"), "{reports:?}");
}

#[test]
fn a_closed_chats_refresh_answer_is_dropped_quietly() {
    let Refreshed { runtime, dropped, mark, .. } = refreshed();
    runtime.wait_idle();
    let quiet = |line: &String| line.contains(&dropped) && line.contains("Dropped");
    assert!(logs::lines_since(mark).iter().any(quiet), "the closed chat's answer was dropped");
    assert_eq!(logs::reports_since(mark, &dropped), Vec::<String>::new());
}

struct Orphaning {
    runtime: Runtime,
    id: String,
    name: String,
    hello: (Uuid, Uuid),
}

impl Orphaning {
    fn new() -> Orphaning {
        let runtime = runtime();
        let id = runtime.create_chat(false);
        let turn = runtime.add_message(&id, chat::Role::User, "Hello.").unwrap();
        let hello = (turn.id, turn.active().unwrap().id);
        runtime.flush();
        let name = runtime.catalog_entry(&id).unwrap().name;
        Orphaning { runtime, id, name, hello }
    }

    fn run(&self, sql: &str) {
        self.runtime.storage.connect(Name::Chat(&self.name)).unwrap().execute_batch(sql).unwrap();
    }

    fn scalar(&self, sql: &str) -> i64 {
        scalar(&*self.runtime.storage, &self.name, sql)
    }

    fn stale(&self) {
        self.run("INSERT INTO record (data) VALUES ('{\"version\":0}')");
    }

    fn marked(&self) -> bool {
        self.runtime.lock().orphaned.contains(&self.id)
    }

    fn edited(&self, text: &str) {
        self.runtime.edit_message(&self.id, self.hello.0, self.hello.1, text).unwrap();
        self.runtime.flush();
    }
}

const RECORDS: &str = "SELECT count(*) FROM record";

#[test]
fn a_save_that_only_appends_leaves_its_sweep_to_return_free_pages_without_a_scan() {
    let orphaning = Orphaning::new();
    orphaning.stale();
    orphaning.run("CREATE TABLE junk (data); INSERT INTO junk VALUES (zeroblob(1048576)); DROP TABLE junk;");
    orphaning.runtime.add_message(&orphaning.id, chat::Role::User, "Again.").unwrap();
    orphaning.runtime.flush();
    assert!(!orphaning.marked() && orphaning.scalar("PRAGMA freelist_count") > 0, "unmarked, with free pages");
    orphaning.runtime.sweep_open_chats();
    assert_eq!((orphaning.scalar(RECORDS), orphaning.scalar("PRAGMA freelist_count")), (1, 0));
}

#[test]
fn an_edit_of_a_saved_message_has_the_next_sweep_scan_once() {
    let orphaning = Orphaning::new();
    orphaning.stale();
    orphaning.edited("Goodbye.");
    assert!(orphaning.marked(), "an edit of a saved message marks the chat");
    orphaning.runtime.sweep_open_chats();
    assert_eq!((orphaning.scalar(RECORDS), orphaning.marked()), (0, false), "its sweep scans");
    orphaning.stale();
    orphaning.runtime.sweep_open_chats();
    assert_eq!(orphaning.scalar(RECORDS), 1, "not again until it is written");
}

#[test]
fn a_sweep_waits_while_a_reply_streams_and_scans_once_it_ends() {
    let orphaning = Orphaning::new();
    orphaning.stale();
    orphaning.edited("Farewell.");
    let streaming = orphaning.runtime.create_chat(false);
    orphaning.runtime.with_chat(&streaming, |chat| chat.streaming = true).unwrap();
    orphaning.runtime.sweep_open_chats();
    assert_eq!(orphaning.scalar(RECORDS), 1, "not while a reply streams");
    orphaning.runtime.with_chat(&streaming, |chat| chat.streaming = false).unwrap();
    orphaning.runtime.sweep_open_chats();
    assert_eq!(orphaning.scalar(RECORDS), 0);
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
fn a_panicking_stream_ends_its_own_generation_alone() {
    let runtime = runtime();
    let events = staging::stream_events(&runtime);
    let id = test_model_chat(&runtime, None, json!({}));
    let generation = runtime.prepare_stream(&id, &Generate::Send("Hi.".to_owned()), None).unwrap();
    runtime.spawn_stream(generation, |_, _| panic!("a stream panicked on purpose"));
    let failed = awaited(&events, |event| matches!(event, StreamEvent::Failed { .. }));
    assert!(matches!(&failed, StreamEvent::Failed { chat_id, error: Error::Panicked("stream") } if *chat_id == id));
    assert!(runtime.lock().generation_threads.is_empty(), "the ended stream's thread is let go");
    let generation = runtime.prepare_stream(&id, &Generate::Send("Again.".to_owned()), None).unwrap();
    let gate = Gate::default();
    let held = gate.clone();
    runtime.spawn_stream(generation, move |runtime, generation| {
        runtime.stream(generation);
        held.wait();
        panic!("a stream panicked after its generation ended");
    });
    awaited(&events, |event| matches!(event, StreamEvent::Failed { .. }));
    let generation = runtime.prepare_stream(&id, &Generate::Send("Once more.".to_owned()), None).unwrap();
    runtime.spawn_stream(generation, |_, _| ());
    gate.open();
    runtime.wait_idle();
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
    let events = staging::stream_events(&runtime);
    runtime.start_stream(runtime.prepare_stream(&id, &Generate::Send("Hi.".to_owned()), None).unwrap());
    awaited(&events, |event| matches!(event, StreamEvent::Delta { .. }));
    {
        let mut shared = runtime.lock();
        shared.generation_stops[&id].store(true, Ordering::SeqCst);
        shared.open_chats.remove(&id);
    }
    gate.open();
    awaited(&events, |event| matches!(event, StreamEvent::Discarded { .. }));
    let shared = runtime.lock();
    assert!(shared.generation_stops.is_empty() && shared.aborts.is_empty());
}

#[test]
fn a_worker_held_on_a_channel_keeps_the_idle_wait_blocked_until_it_is_released() {
    let runtime = runtime();
    let (release, held) = mpsc::channel::<()>();
    let ended = Arc::new(AtomicBool::new(false));
    let ending = Arc::clone(&ended);
    let hold = move |_: &Runtime| {
        let received = held.recv();
        ending.store(true, Ordering::SeqCst);
        received
    };
    runtime.spawn_worker("held", hold, |_, _| {});
    runtime.spawn_worker("release", move |_| release.send(()), |_, _| {});
    runtime.wait_idle();
    assert!(ended.load(Ordering::SeqCst), "the wait returned before the held worker ended");
}

fn named(runtime: &Runtime, id: &str) -> Option<String> {
    runtime.chat_status(id).unwrap();
    runtime.wait_idle();
    runtime.chat_status(id).unwrap().name
}

type Routed = (Runtime, String, Gate, Requests, mpsc::Receiver<()>);

fn routed_chat(held: usize, failed: &'static [usize]) -> Routed {
    let (routes, gate, asked, (arrive, arrived)) =
        (Routes::default(), Gate::default(), AtomicUsize::new(0), mpsc::channel());
    let (hold, models) = (gate.clone(), json!({"data": [{"id": "a", "name": "A"}, {"id": "b", "name": "B"}]}));
    let requests = routes.route("openrouter.ai", move |_, _| {
        let at = asked.fetch_add(1, Ordering::SeqCst);
        if at == held {
            let _ = arrive.send(());
            hold.wait();
        }
        (if failed.contains(&at) { 500 } else { 200 }, models.to_string())
    });
    let runtime = scratch::prepare_on(&Memory::default(), &routes);
    staging::stage_stub_account(&runtime);
    let id = staging::openrouter_chat(&runtime, "a", None, json!({"account": STUB_ACCOUNT, "context_size": 8192}));
    (runtime, id, gate, requests, arrived)
}

fn edit_preset(runtime: &Runtime, id: &str, model: &str) -> Option<String> {
    runtime.save_library_object(Kind::Connection, Some("Router"), "Router", &map(json!({"model": model}))).unwrap();
    runtime.chat_status(id).unwrap().name
}

#[test]
fn an_openrouter_chat_is_named_as_its_model_is_listed_and_an_unlisted_model_not_at_all() {
    let (runtime, id, ..) = routed_chat(usize::MAX, &[]);
    let listed = named(&runtime, &id);
    staging::set_connection(&runtime, &id, json!({"model": "c"}));
    assert_eq!((listed.as_deref(), named(&runtime, &id)), (Some("A"), None));
}

#[test]
fn an_openai_compatible_or_llamacpp_chat_is_named_by_its_model_setting_at_once_with_no_server() {
    let runtime = runtime();
    let compatible = staging::compatible_chat(&runtime, json!({"model": "m"}));
    let names = [compatible, staging::llamacpp_chat(&runtime, json!({"model": "x.gguf"}))]
        .map(|id| runtime.chat_status(&id).unwrap().name);
    assert_eq!(names.each_ref().map(Option::as_deref), [Some("m"), Some("x.gguf")]);
}

#[test]
fn a_change_the_name_depends_on_clears_it_at_once_from_the_chat_or_its_preset_and_others_keep_it_unasked() {
    let (runtime, id, gate, requests, _) = routed_chat(1, &[]);
    let first = named(&runtime, &id);
    runtime.save_preset_as(&id, Kind::Connection, "Router").unwrap();
    runtime.update_chat_settings(&id, &settings_patch!(sampler_overrides: map(json!({"temperature": 0.5})))).unwrap();
    runtime.start_connection_metadata_refresh(&id);
    let kept = runtime.chat_status(&id).unwrap().name;
    let cleared = edit_preset(&runtime, &id, "b");
    gate.open();
    let renamed = named(&runtime, &id);
    staging::set_connection(&runtime, &id, json!({"model": "a"}));
    let names = [first, kept, cleared, renamed, named(&runtime, &id)];
    assert_eq!(names.each_ref().map(Option::as_deref), [Some("A"), Some("A"), None, Some("B"), Some("A")]);
    assert_eq!(received(&requests).len(), 3, "asked once for each change of model");
}

#[test]
fn a_name_fetched_under_settings_since_changed_back_is_dropped_and_its_ask_left_unasked_to_be_asked_again() {
    let (runtime, id, gate, requests, arrived) = routed_chat(0, &[]);
    runtime.save_preset_as(&id, Kind::Connection, "Router").unwrap();
    {
        let mut shared = runtime.lock();
        let (opening, ask) = shared.ask_name(&id, None).unwrap();
        shared.config.update_item(Kind::Connection, "Router", &map(json!({"model": "b"}))).unwrap();
        let asked = id.clone();
        let refresh = move |runtime: &Runtime| runtime.refresh_opening(&asked, Some(opening), false, ask);
        runtime.spawn_worker("connection-metadata", refresh, |_, _| {});
    }
    arrived.recv_timeout(Duration::from_secs(10)).expect("the request asked under a and fetched under b arrives");
    let pending = edit_preset(&runtime, &id, "a");
    gate.open();
    runtime.wait_idle();
    assert_eq!((pending, named(&runtime, &id).as_deref(), received(&requests).len()), (None, Some("A"), 2));
}

#[test]
fn a_failed_name_is_asked_again_by_a_refresh_a_test_or_a_read_after_a_saved_key_and_never_displaces_an_answer() {
    let (runtime, id, _, requests, _) = routed_chat(usize::MAX, &[0, 1, 3]);
    named(&runtime, &id);
    let failed = named(&runtime, &id);
    let asked = received(&requests).len();
    runtime.start_connection_metadata_refresh(&id);
    runtime.wait_idle();
    runtime.test_chat_connection(&id).unwrap();
    runtime.save_api_key(openrouter::KEY, STUB_ACCOUNT, "fresh").unwrap();
    named(&runtime, &id);
    let mut shared = runtime.lock();
    let (naming, spent) = (shared.chat(&id).unwrap().state.naming(&shared.config), shared.requests);
    shared.land_name(&id, spent, Some((naming, Named::Failed(Stamp::default()))));
    drop(shared);
    let name = runtime.chat_status(&id).unwrap().name;
    assert_eq!((failed, asked, name.as_deref(), received(&requests).len()), (None, 1, Some("A"), 4));
}
