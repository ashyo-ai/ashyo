use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Map, json};

use super::{Catalog, CatalogEntry, Error, Runtime, StreamEvent, catalog, test_runtime};
use crate::chat::{self, Bundle, Chat};
use crate::config::{Config, Kind};
use crate::provider::openrouter;
use crate::settings_patch;
use crate::transcript::{Format, Include};

const PROVIDERS: &str = r#"{"data":[{"slug":"chutes","name":"Chutes"}]}"#;

fn loopback_runtime(name: &str, port: u16) -> Runtime {
    let runtime = test_runtime("provider", name);
    let mut shared = runtime.lock();
    let provider = (shared.config.providers.iter_mut()).find(|provider| provider.key == openrouter::KEY).unwrap();
    provider.address = "127.0.0.1".to_owned();
    provider.port = Some(port.into());
    provider.ssl = false;
    drop(shared);
    runtime
}

fn openrouter_chat(runtime: &Runtime) -> String {
    let id = runtime.create_chat(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(openrouter::KEY)),
        connection_overrides: Map::from_iter([("model".to_owned(), json!("test/model-1"))]),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    id
}

fn serve(handler: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handler = Arc::new(handler);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let handler = Arc::clone(&handler);
            thread::spawn(move || {
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
                let mut header = String::new();
                while reader.read_line(&mut header).unwrap() > 0 && header != "\r\n" {
                    header.clear();
                }
                let (status, body) = handler(&path);
                let head =
                    format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            });
        }
    });
    port
}

fn folder_chat(runtime: &Runtime, change: impl FnOnce(&mut Chat, &mut Config)) -> Chat {
    let mut config = runtime.config();
    let mut chat = Chat { state: config.defaults.clone(), ..Chat::new(None) };
    change(&mut chat, &mut config);
    chat.to_bundle().write(&runtime.paths.chats_dir.join(&chat.id)).unwrap();
    runtime.rescan().unwrap();
    chat
}

#[test]
fn an_open_reads_and_parses_the_chat_off_the_lock_and_answers_with_an_event() {
    let runtime = test_runtime("open", "off-lock");
    let chat = folder_chat(&runtime, |chat, _| chat.name = Some("Tea".to_owned()));
    let id = chat.id.clone();
    let messages = runtime.paths.chats_dir.join(&id).join("messages.jsonl");
    let written = fs::read_to_string(&messages).unwrap();
    fs::remove_file(&messages).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(&messages).status().unwrap().success());
    let events = runtime.stream_events();
    runtime.start_open_chat(&id, 24);
    let mut pipe = fs::OpenOptions::new().write(true).open(&messages).unwrap();
    let held = runtime.state.shared.try_lock().expect("the read holds no lock");
    pipe.write_all(written.as_bytes()).unwrap();
    drop(pipe);
    let file = runtime.paths.chats_dir.join(chat::file_name(chat.time_created, &id));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !file.exists() {
        assert!(Instant::now() < deadline, "the parse never ended while the lock was held");
        thread::sleep(Duration::from_millis(2));
    }
    drop(held);
    let (opened, view) = loop {
        match events.recv_timeout(Duration::from_secs(10)).expect("the open answers") {
            StreamEvent::Opened { chat_id, view, .. } => break (chat_id, view),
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
fn a_chat_shows_its_last_turns_and_loads_the_rest_after_or_closes_committing_what_is_pending() {
    let runtime = test_runtime("open", "in-parts");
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
    let whole = Bundle::open(&path).unwrap();
    let count = whole.turns.len();
    runtime.start_open_chat(&id, 2);
    let StreamEvent::Opened { view, .. } = awaited(&events, |event| matches!(event, StreamEvent::Opened { .. })) else {
        unreachable!()
    };
    let indices: Vec<usize> = view.turns.iter().map(|turn| turn.index).collect();
    assert_eq!(
        (indices, view.above, view.loading),
        (vec![count - 2, count - 1], count - 2, Some((2, count))),
        "the screen's turns first, numbered from the stored path length"
    );
    let loaded = |runtime: &Runtime| runtime.with_chat(&id, |chat| chat.unloaded.is_none()).unwrap();
    awaited(&events, |event| matches!(event, StreamEvent::Loaded { .. }) && loaded(&runtime));
    assert_eq!(runtime.with_chat(&id, |chat| chat.to_bundle().turns).unwrap(), whole.turns, "then the rest");
    runtime.close_chat(&id).unwrap();
    let (_, _, rest) = runtime.load_chat(&id, false, 1).unwrap();
    let (opening, reader) = rest.expect("more to read");
    let exported =
        runtime.export_transcript(&id, "Tea", Format::PlainText, Include::default(), &path.with_extension("txt"));
    assert!(matches!(exported, Err(Error::Chat(chat::Error::StillLoading))), "no export until it is in: {exported:?}");
    let message = runtime.with_chat(&id, |chat| chat.turns[0].alternates[0].id().to_owned()).unwrap();
    let itemized = runtime.read_message_itemization(&id, &message).map(|_| ());
    assert!(matches!(itemized, Err(Error::Chat(chat::Error::StillLoading))), "nor Itemization: {itemized:?}");
    runtime.close_chat(&id).unwrap();
    runtime.load_rest(&id, opening, reader).unwrap();
    assert!(runtime.with_chat(&id, |_| ()).is_err(), "a load stops once its chat closes");
    let (_, _, rest) = runtime.load_chat(&id, false, 1).unwrap();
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
    assert_ne!(chat::listing(&path).unwrap().persona, "Ghost", "committed");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection.execute("UPDATE turn SET active = 0 WHERE seq = 0", []).unwrap();
    drop(connection);
    let fork = runtime.open_chat(&id).unwrap().turns[count - 2].id.clone();
    runtime.switch_leaf(&id, Some(&fork)).unwrap();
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
fn a_delete_refuses_while_the_chat_saves() {
    let runtime = test_runtime("delete", "saving");
    let id = runtime.create_chat(None);
    runtime.rename_chat(&id, "Tea").unwrap();
    runtime.flush();
    let path = runtime.catalog_entry(&id).unwrap().path;
    let bundle = Bundle::open(&path).unwrap();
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
        assert_eq!(Bundle::open(&path).unwrap(), bundle, "closed {closed}: the file is untouched");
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
fn a_chat_reopened_mid_fetch_records_no_provider_names() {
    let runtime: Arc<OnceLock<Runtime>> = Arc::default();
    let chat_id: Arc<OnceLock<String>> = Arc::default();
    let (reopener, id_cell) = (Arc::clone(&runtime), Arc::clone(&chat_id));
    let listings = AtomicUsize::new(0);
    let port = serve(move |path| {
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
    let id = openrouter_chat(runtime);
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

static ENTERED: AtomicBool = AtomicBool::new(false);
static RELEASED: AtomicBool = AtomicBool::new(false);

fn gated(dir: &Path) -> chat::Result<PathBuf> {
    ENTERED.store(true, Ordering::SeqCst);
    while !RELEASED.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(2));
    }
    chat::STEPS[0](dir)
}

#[test]
fn a_migration_starts_once_no_chat_streams_runs_to_its_end_and_counts_as_saving() {
    let mut runtime = test_runtime("migrate", "stream-wait");
    runtime.steps = &[gated];
    let id = folder_chat(&runtime, |chat, _| chat.name = Some("Tea".to_owned())).id;
    let other = runtime.create_chat(None);
    let stream = |on: bool| runtime.with_chat(&other, |chat| chat.streaming = on).unwrap();
    stream(true);
    let events = runtime.stream_events();
    runtime.start_open_chat(&id, 24);
    thread::sleep(Duration::from_millis(250));
    assert!(!ENTERED.load(Ordering::SeqCst), "no migration starts while a chat streams");
    assert!(runtime.saving().is_empty(), "waiting to start is not saving");
    stream(false);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ENTERED.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "the migration never started after the stream");
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(runtime.saving(), std::slice::from_ref(&id));
    assert!(matches!(runtime.delete_chat(&id), Err(Error::ChatSaving)), "a migrating chat is not deleted");
    stream(true);
    RELEASED.store(true, Ordering::SeqCst);
    let opened = loop {
        match events.recv_timeout(Duration::from_secs(10)).expect("the open answers") {
            StreamEvent::Opened { chat_id, .. } => break chat_id,
            StreamEvent::OpenFailed { error, .. } => panic!("the open failed: {error}"),
            _ => continue,
        }
    };
    assert_eq!(opened, id, "a stream begun meanwhile leaves the migration to finish");
    assert!(runtime.saving().is_empty());
}

fn refused(dir: &Path) -> chat::Result<PathBuf> {
    Err(chat::Error::MissingFile { path: dir.join("refused") })
}

static MOVES: AtomicUsize = AtomicUsize::new(0);

fn to_database(dir: &Path) -> chat::Result<PathBuf> {
    MOVES.fetch_add(1, Ordering::SeqCst);
    let file = dir.with_extension("db");
    rusqlite::Connection::open(&file).unwrap().pragma_update(None, "user_version", 1).unwrap();
    Ok(file)
}

#[test]
fn a_migrated_chat_is_found_where_its_migration_moved_it() {
    let mut runtime = test_runtime("migrate", "moved");
    runtime.steps = &[to_database, refused];
    let id = folder_chat(&runtime, |chat, _| chat.name = Some("Tea".to_owned())).id;
    let file = runtime.paths.chats_dir.join(&id).with_extension("db");
    assert!(runtime.migrate_chat(&id).is_err(), "the second step fails");
    assert_eq!(runtime.catalog_entry(&id).unwrap().path, file, "where the first step left it");
    runtime.steps = &[to_database];
    assert_eq!(runtime.migrate_chat(&id).unwrap(), (file, id), "a later migration finds it current");
    assert_eq!(MOVES.load(Ordering::SeqCst), 1);
}

#[test]
fn a_chat_whose_id_is_no_uuid_opens_under_the_fresh_one_its_migration_gives_it() {
    let runtime = test_runtime("migrate", "fresh-id");
    let mut chat = Chat { name: Some("Tea".to_owned()), ..Chat::new(None) };
    chat.id = "tea".to_owned();
    chat.to_bundle().write(&runtime.paths.chats_dir.join("tea")).unwrap();
    runtime.rescan().unwrap();
    let opened = runtime.open_chat("tea").unwrap();
    assert!(uuid::Uuid::try_parse(&opened.id).is_ok(), "{}", opened.id);
    assert_eq!(runtime.catalog_entry(&opened.id).unwrap().display_name, "Tea");
    assert!(runtime.catalog_entry("tea").is_none(), "listed under the new id alone");
    assert_eq!(runtime.open_chat("tea").unwrap().id, opened.id, "a later request for the old id follows it");
}

#[test]
fn only_a_chat_written_since_its_last_sweep_is_swept_again() {
    let runtime = test_runtime("sweep", "written");
    let id = runtime.create_chat(None);
    runtime.rename_chat(&id, "Tea").unwrap();
    assert!(runtime.flush().is_empty());
    let path = runtime.catalog_entry(&id).unwrap().path;
    let stale = || {
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute("INSERT INTO record (data) VALUES ('{\"version\":0}')", []).unwrap();
    };
    let records = || -> i64 {
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.query_row("SELECT count(*) FROM record", [], |row| row.get(0)).unwrap()
    };
    stale();
    runtime.sweep_open_chats();
    assert_eq!(records(), 0, "swept after its write");
    stale();
    runtime.sweep_open_chats();
    assert_eq!(records(), 1, "not again until it is written");
    runtime.rename_chat(&id, "Coffee").unwrap();
    assert!(runtime.flush().is_empty());
    let streaming = runtime.create_chat(None);
    runtime.with_chat(&streaming, |chat| chat.streaming = true).unwrap();
    runtime.sweep_open_chats();
    assert_eq!(records(), 1, "not while a reply streams");
    runtime.with_chat(&streaming, |chat| chat.streaming = false).unwrap();
    runtime.sweep_open_chats();
    assert_eq!(records(), 0, "swept after the next write, once the reply ends");
}

#[test]
fn a_clean_close_while_the_chat_is_swept_is_not_saving() {
    let runtime = test_runtime("sweep", "close");
    let id = runtime.create_chat(None);
    runtime.rename_chat(&id, "Tea").unwrap();
    assert!(runtime.flush().is_empty());
    runtime.lock().sweeping.push(id.clone());
    assert!(!runtime.close_chat(&id).unwrap(), "nothing left to write");
    assert!(runtime.saving().is_empty());
}

#[test]
fn a_rescan_reads_a_chat_folder_again_only_once_its_metadata_changes() {
    let runtime = test_runtime("catalog", "folder-stamp");
    let id = folder_chat(&runtime, |chat, _| chat.name = Some("Tea".to_owned())).id;
    let dir = runtime.paths.chats_dir.join(&id);
    let size = || runtime.catalog_entry(&id).unwrap().file_size;
    let listed = size();
    fs::write(dir.join("extra"), "0123456789").unwrap();
    runtime.rescan().unwrap();
    assert_eq!(size(), listed, "an unchanged folder keeps its listing");
    let meta = fs::File::options().append(true).open(dir.join("meta.json")).unwrap();
    meta.set_modified(SystemTime::now() + Duration::from_secs(1)).unwrap();
    runtime.rescan().unwrap();
    assert_eq!(size(), listed + 10, "read again once its metadata changes");
}

#[test]
fn a_rescan_keeps_what_was_written_or_deleted_while_it_scanned() {
    let runtime = test_runtime("catalog", "rescan-merge");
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
fn a_migration_cut_short_before_its_folder_goes_lists_and_migrates_again_as_one_chat() {
    let runtime = test_runtime("migrate", "cut-short");
    let cut_short = |id: &str| {
        let mut chat = Chat { name: Some(id.to_owned()), ..Chat::new(None) };
        chat.id = id.to_owned();
        let dir = runtime.paths.chats_dir.join(id);
        chat.to_bundle().write(&dir).unwrap();
        chat::STEPS[0](&dir).unwrap()
    };
    cut_short("coffee");
    runtime.rescan().unwrap();
    runtime.delete_chat("coffee").unwrap();
    let left = cut_short("tea");
    runtime.rescan().unwrap();
    let listed: Vec<String> = runtime.list_chats().into_iter().map(|entry| entry.meta.id).collect();
    assert_eq!(listed, ["tea"], "the folder lists, the database its migration left does not");
    let opened = runtime.open_chat("tea").unwrap();
    assert_eq!(runtime.catalog_entry(&opened.id).unwrap().path, left, "migrated again into the same file");
    let files = fs::read_dir(&runtime.paths.chats_dir).unwrap().count();
    assert_eq!(files, 1, "one chat, and nothing left of the one deleted before its migration ran again");
}

#[test]
fn an_export_and_a_rename_reaching_a_closed_chat_migrate_it_first() {
    let mut runtime = test_runtime("migrate", "first");
    runtime.steps = &[refused];
    runtime.save_library_object(Kind::Persona, None, "Ada", &Map::new()).unwrap();
    let id = folder_chat(&runtime, |chat, config| {
        chat.update_settings(config, &settings_patch!(persona: Some("Ada".to_owned()))).unwrap();
    })
    .id;
    let dir = runtime.paths.chats_dir.join(&id);
    let bundle = Bundle::read(&dir).unwrap();
    let path = runtime.paths.data_dir().join("Tea.txt");
    let exported = runtime.export_transcript(&id, "Tea", Format::PlainText, Include::default(), &path);
    assert!(matches!(exported, Err(Error::Chat(chat::Error::MissingFile { .. }))), "{exported:?}");
    assert!(!path.exists(), "nothing exported from an unmigrated chat");
    runtime.rename_preset(Kind::Persona, "Ada", "Eve").unwrap();
    let failures = runtime.flush();
    assert!(
        matches!(&failures[..], [failure] if failure.contains("still names the old persona \"Ada\"")),
        "{failures:?}"
    );
    assert_eq!(Bundle::read(&dir).unwrap(), bundle, "the unmigrated chat still names Ada");
}
