use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, json};

use super::{Error, Runtime, StreamEvent, test_runtime};
use crate::chat::{self, Bundle};
use crate::config::Kind;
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

#[test]
fn an_open_reads_and_parses_the_chat_off_the_lock_and_answers_with_an_event() {
    let runtime = test_runtime("open", "off-lock");
    let id = runtime.create_chat(None);
    runtime.rename_chat(&id, "Tea").unwrap();
    runtime.close_chat(&id).unwrap();
    let dir = runtime.paths.chats_dir.join(&id);
    let messages = dir.join("messages.jsonl");
    let written = fs::read_to_string(&messages).unwrap();
    fs::remove_file(&messages).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(&messages).status().unwrap().success());
    let events = runtime.stream_events();
    let loads = || crate::chat::LOADS.load(Ordering::SeqCst);
    let before = loads();
    runtime.start_open_chat(&id);
    let mut pipe = fs::OpenOptions::new().write(true).open(&messages).unwrap();
    let held = runtime.state.shared.try_lock().expect("the read holds no lock");
    pipe.write_all(written.as_bytes()).unwrap();
    drop(pipe);
    let deadline = Instant::now() + Duration::from_secs(10);
    while loads() == before {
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

#[test]
fn a_wait_for_sweeps_returns_once_a_held_sweep_finishes() {
    let runtime = Arc::new(test_runtime("sweep", "wait"));
    runtime.wait_for_sweeps();
    runtime.lock().sweeping.push("held".to_owned());
    let waiter = {
        let runtime = Arc::clone(&runtime);
        thread::spawn(move || runtime.wait_for_sweeps())
    };
    thread::sleep(Duration::from_millis(50));
    assert!(!waiter.is_finished(), "the wait holds while a sweep runs");
    runtime.lock().sweeping.clear();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !waiter.is_finished() {
        assert!(Instant::now() < deadline, "the wait never ended after the sweep");
        thread::sleep(Duration::from_millis(2));
    }
    waiter.join().unwrap();
}

#[test]
fn a_delete_refuses_while_the_chats_merge_or_sweep_runs() {
    let runtime = test_runtime("delete", "saving");
    let id = runtime.create_chat(None);
    runtime.rename_chat(&id, "Tea").unwrap();
    let dir = runtime.paths.chats_dir.join(&id);
    let bundle = Bundle::read(&dir).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    runtime.lock().generation_stops.insert(id.clone(), Arc::clone(&stop));
    runtime.with_chat(&id, |chat| chat.streaming = true).unwrap();
    for merging in [true, false] {
        {
            let mut shared = runtime.lock();
            let held = if merging { &mut shared.merging } else { &mut shared.sweeping };
            held.push(id.clone());
        }
        assert!(matches!(runtime.delete_chat(&id), Err(Error::ChatSaving)), "merging {merging}");
        assert!(runtime.with_chat(&id, |_| ()).is_ok(), "merging {merging}: still registered");
        assert!(runtime.catalog_entry(&id).is_some(), "merging {merging}: still cataloged");
        assert_eq!(Bundle::read(&dir).unwrap(), bundle, "merging {merging}: the directory is untouched");
        assert!(!stop.load(Ordering::SeqCst), "merging {merging}: the reply streams on");
        let mut shared = runtime.lock();
        shared.merging.clear();
        shared.sweeping.clear();
    }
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
    let event = events.recv_timeout(Duration::from_secs(10)).unwrap();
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
    Ok(dir.to_owned())
}

#[test]
fn a_migration_starts_once_no_chat_streams_runs_to_its_end_and_counts_as_saving() {
    let mut runtime = test_runtime("migrate", "stream-wait");
    runtime.steps = &[gated];
    let id = runtime.create_chat(None);
    runtime.rename_chat(&id, "Tea").unwrap();
    runtime.close_chat(&id).unwrap();
    runtime.wait_for_sweeps();
    let other = runtime.create_chat(None);
    let stream = |on: bool| runtime.with_chat(&other, |chat| chat.streaming = on).unwrap();
    stream(true);
    let events = runtime.stream_events();
    runtime.start_open_chat(&id);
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
    let id = runtime.create_chat(None);
    runtime.rename_chat(&id, "Tea").unwrap();
    runtime.close_chat(&id).unwrap();
    runtime.wait_for_sweeps();
    let file = runtime.paths.chats_dir.join(&id).with_extension("db");
    assert!(runtime.migrate_chat(&id).is_err(), "the second step fails");
    assert_eq!(runtime.catalog_entry(&id).unwrap().path, file, "where the first step left it");
    runtime.steps = &[to_database];
    assert_eq!(runtime.migrate_chat(&id).unwrap(), file, "a later migration finds it current");
    assert_eq!(MOVES.load(Ordering::SeqCst), 1);
}

#[test]
fn an_export_and_a_rename_reaching_a_closed_chat_migrate_it_first() {
    let mut runtime = test_runtime("migrate", "first");
    runtime.steps = &[refused];
    runtime.save_library_object(Kind::Persona, None, "Ada", &Map::new()).unwrap();
    let id = runtime.create_chat(None);
    runtime.update_chat_settings(&id, &settings_patch!(persona: Some("Ada".to_owned()))).unwrap();
    runtime.close_chat(&id).unwrap();
    runtime.wait_for_sweeps();
    let dir = runtime.paths.chats_dir.join(&id);
    let bundle = Bundle::read(&dir).unwrap();
    let path = runtime.paths.data_dir().join("Tea.txt");
    let exported = runtime.export_transcript(&id, "Tea", Format::PlainText, Include::default(), &path);
    assert!(matches!(exported, Err(Error::Chat(chat::Error::MissingFile { .. }))), "{exported:?}");
    assert!(!path.exists(), "nothing exported from an unmigrated chat");
    let renamed = runtime.rename_preset(Kind::Persona, "Ada", "Eve");
    assert!(matches!(renamed, Err(Error::PropagationIncomplete { .. })), "{renamed:?}");
    assert_eq!(Bundle::read(&dir).unwrap(), bundle, "the unmigrated chat still names Ada");
}
