//! The runtime's tests that reach into its private state.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use serde_json::{Map, json};

use super::{Runtime, StreamEvent, test_runtime};
use crate::provider::openrouter;
use crate::settings_patch;

const PROVIDERS: &str = r#"{"data":[{"slug":"chutes","name":"Chutes"}]}"#;

/// OpenRouter over loopback HTTP; providers are code-owned, so no config can point one there.
fn loopback_runtime(name: &str, port: u16) -> Runtime {
    let runtime = test_runtime("provider", name);
    let mut shared = runtime.lock();
    let provider = (shared.config.providers.iter_mut())
        .find(|provider| provider.key == openrouter::KEY)
        .unwrap();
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

/// Answers each request with the status and body `handler` gives for its path.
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
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            });
        }
    });
    port
}

#[test]
fn a_chat_reopened_while_its_metadata_is_fetched_records_no_provider_names() {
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
            // The reopening's own refresh, which learns nothing.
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
    assert_eq!(
        names,
        HashMap::from([("chutes".to_owned(), "Chutes".to_owned())])
    );
}
