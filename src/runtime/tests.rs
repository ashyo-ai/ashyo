use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, json};

use super::{Error, Runtime, StreamEvent, test_runtime};
use crate::chat::Bundle;
use crate::provider::openrouter;
use crate::settings_patch;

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
    fs::remove_file(&messages).unwrap();
    fs::write(&messages, &written).unwrap();
    runtime.close_chat(&id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !runtime.lock().sweeping.is_empty() {
        assert!(Instant::now() < deadline, "the close never swept");
        thread::sleep(Duration::from_millis(2));
    }
    runtime.lock().sweeping.push(id.clone());
    runtime.start_open_chat(&id);
    thread::sleep(Duration::from_millis(50));
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)), "an open waits for the sweep");
    runtime.lock().sweeping.clear();
    let opened = loop {
        match events.recv_timeout(Duration::from_secs(10)).expect("the open answers") {
            StreamEvent::Opened { chat_id, .. } => break chat_id,
            _ => continue,
        }
    };
    assert_eq!(opened, id);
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
    runtime.delete_chat(&id).unwrap();
    assert!(stop.load(Ordering::SeqCst), "deleted, the reply is stopped");
    assert!(!dir.exists() && runtime.catalog_entry(&id).is_none());
    assert!(matches!(runtime.with_chat(&id, |_| ()), Err(Error::ChatNotLoaded)));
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

#[test]
fn a_delete_carries_on_when_the_reply_it_meant_to_stop_has_ended() {
    let runtime = Arc::new(test_runtime("delete", "stream-ended"));
    for _ in 0..10 {
        let id = runtime.create_chat(None);
        runtime.rename_chat(&id, "Tea").unwrap();
        runtime.with_chat(&id, |chat| chat.streaming = true).unwrap();
        let held = runtime.lock();
        let deleter = {
            let (runtime, id) = (Arc::clone(&runtime), id.clone());
            thread::spawn(move || runtime.delete_chat(&id))
        };
        thread::sleep(Duration::from_millis(1));
        drop(held);
        let deadline = Instant::now() + Duration::from_secs(1);
        while runtime.state.shared.try_lock().is_ok() && Instant::now() < deadline {}
        loop {
            if let Ok(mut shared) = runtime.state.shared.try_lock() {
                if let Some(chat) = shared.registered_chats.get_mut(&id) {
                    chat.streaming = false;
                }
                break;
            }
        }
        deleter.join().unwrap().unwrap();
        assert!(!runtime.paths.chats_dir.join(&id).exists());
    }
}
