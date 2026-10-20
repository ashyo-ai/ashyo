#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use ashyo::chat::{Chat, Message, Patch};
use ashyo::config::{Config, Kind, ProviderKey};
use ashyo::context::{LoreRolls, Snapshot};
use ashyo::provider::{codex, koboldcpp, llamacpp, openai_compatible, openrouter};
use ashyo::runtime::{Runtime, StreamEvent};
use ashyo::settings_patch;
use serde_json::{Value, json};
use uuid::Uuid;

use super::codex_support;
use super::json::map;
use super::port::point_at_loopback;
use super::scratch;
use super::transcript;

pub const LLAMA: &str = "meta-llama/llama-3.1-8b-instruct";

pub const STUB_ACCOUNT: &str = "Stub";

pub const STUB_KEY: &str = "stub-key";

pub fn api_key(key: &str) -> Value {
    json!({"type": "api_key", "api_key": key})
}

pub fn stage_account(runtime: &Runtime, provider: ProviderKey, account: &str, key: &str) {
    runtime.set_credential(provider, account, api_key(key)).unwrap();
}

pub fn stage_stub_account(runtime: &Runtime) {
    stage_account(runtime, openrouter::KEY, STUB_ACCOUNT, STUB_KEY);
}

pub const KOBOLDCPP_ERROR_BODY: &str = r#"{"detail":{"msg":"Model failed to load.","type":"service_unavailable"}}"#;

pub fn fixture(path: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(path);
    fs::read_to_string(path).unwrap()
}

pub fn golden(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/goldens").join(format!("{name}.golden"));
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

pub fn stage_instruct(runtime: &Runtime, values: Value) {
    let mut instruct = map(json!({
        "stop_sequence": "",
        "sequences_as_stop_strings": true,
        "wrap_sequences_with_newlines": false,
        "include_names": "never",
        "system_uses_user_format": false,
        "user_prefix": "User:\n",
        "user_suffix": "\n\n",
        "user_filler_message": "",
        "assistant_prefix": "Assistant:\n",
        "assistant_suffix": "\n\n",
        "turn_end_assistant_prefix": "",
        "system_prefix": "System:\n",
        "system_suffix": "\n\n",
        "story_string_prefix": "",
        "story_string_suffix": "\n\n",
    }));
    instruct.extend(map(values));
    let name = "Raw role labels";
    runtime.save_library_object(Kind::InstructTemplate, Some(name), name, &instruct).unwrap();
}

pub fn stage_context(runtime: &Runtime, values: Value) {
    runtime.save_library_object(Kind::ContextTemplate, Some("Default"), "Default", &map(values)).unwrap();
}

pub fn stage_rows(runtime: &Runtime, rows: &Value) {
    stage_context(runtime, json!({"rows": rows, "trim_spaces": false, "names_as_stop_strings": false}));
}

pub fn stage_book(runtime: &Runtime, entries: &Value) {
    runtime.save_library_object(Kind::LoreBook, None, "World", &map(json!({"entries": entries}))).unwrap();
    let books = map(json!({"lore_books": ["World"]}));
    runtime.save_library_object(Kind::Character, Some("Assistant"), "Assistant", &books).unwrap();
}

pub fn stage_rain_book(runtime: &Runtime) {
    stage_rows(runtime, &json!([{"section": "system_prompt"}, {"section": "lore_early"}]));
    stage_book(runtime, &json!([{"constant": true, "probability": 30, "content": "Rain falls."}]));
}

pub fn roll_rain(snapshot: &mut Snapshot, roll: i64) {
    snapshot.lore.rolls =
        LoreRolls { rolls: BTreeMap::from([(("World".to_owned(), 0), roll)]), ..LoreRolls::default() };
}

pub fn rain_trigger(snapshot: &Snapshot) -> String {
    snapshot.plan.candidates.iter().find(|item| item.kind.is_lore()).unwrap().provenance.trigger_label()
}

pub fn stage(runtime: &Runtime, values: Value) {
    stage_instruct(runtime, values);
    stage_rows(runtime, &json!([{"section": "system_prompt"}]));
}

#[track_caller]
pub fn staged(name: &str) -> Runtime {
    let runtime = scratch::runtime(name);
    stage(&runtime, json!({}));
    runtime
}

pub fn open_chat(runtime: &Runtime, provider: ProviderKey, system_prompt: Option<&str>, connection: Value) -> String {
    let id = runtime.create_chat(None, false);
    let patch = settings_patch!(
        connection_provider: Patch::Set(provider),
        system_prompt: system_prompt.map_or(Patch::Keep, |text| Patch::Set(text.to_owned())),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    set_connection(runtime, &id, connection);
    id
}

fn merged(defaults: Value, values: Value) -> Value {
    let mut merged = map(defaults);
    merged.extend(map(values));
    Value::Object(merged)
}

pub fn koboldcpp_chat(runtime: &Runtime, port: u16, system_prompt: Option<&str>) -> String {
    open_chat(runtime, koboldcpp::KEY, system_prompt, json!({"address": "127.0.0.1", "port": port}))
}

pub fn brief_koboldcpp_chat(runtime: &Runtime, port: u16) -> String {
    let connection = json!({"address": "127.0.0.1", "port": port, "context_size": 8192});
    open_chat(runtime, koboldcpp::KEY, Some("Be brief."), connection)
}

pub fn llamacpp_chat(runtime: &Runtime, port: u16, connection: Value) -> String {
    let connection = merged(json!({"address": "127.0.0.1", "port": port}), connection);
    open_chat(runtime, llamacpp::KEY, Some("Be brief."), connection)
}

pub fn openrouter_chat(runtime: &Runtime, model: &str, system_prompt: Option<&str>, connection: Value) -> String {
    open_chat(runtime, openrouter::KEY, system_prompt, merged(json!({"model": model}), connection))
}

pub fn test_model_chat(runtime: &Runtime, system_prompt: Option<&str>, connection: Value) -> String {
    openrouter_chat(runtime, "test/model-1", system_prompt, connection)
}

pub fn compatible_chat(runtime: &Runtime, base_url: &str, connection: Value) -> String {
    open_chat(runtime, openai_compatible::KEY, Some("Be brief."), merged(json!({"base_url": base_url}), connection))
}

pub fn codex_chat(runtime: &Runtime, system_prompt: Option<&str>, connection: Value) -> String {
    let connection = merged(json!({"model": "gpt-5.3-codex", "account": codex_support::ACCOUNT}), connection);
    open_chat(runtime, codex::KEY, system_prompt, connection)
}

pub fn stub_openrouter_chat(runtime: &Runtime, model: &str) -> String {
    stage_stub_account(runtime);
    openrouter_chat(runtime, model, Some("Be brief."), json!({"account": STUB_ACCOUNT, "context_size": 8192}))
}

pub fn logged_in_codex_chat(runtime: &Runtime) -> String {
    codex_support::stage_login(runtime, codex_support::ACCOUNT, 3600);
    codex_chat(runtime, Some("Be brief."), json!({"context_size": 8192}))
}

pub fn live_chat(runtime: &Runtime, id: &str) -> Chat {
    runtime.with_chat(id, |chat| chat.clone()).unwrap()
}

pub fn loopback_openrouter_config(runtime: &Runtime, port: u16) -> Config {
    let mut config = runtime.config();
    let provider = config.providers.iter_mut().find(|provider| provider.key == openrouter::KEY).unwrap();
    point_at_loopback(provider, port, None);
    config
}

pub fn set_connection(runtime: &Runtime, id: &str, values: Value) {
    let patch = settings_patch!(connection_overrides: map(values));
    runtime.update_chat_settings(id, &patch).unwrap();
}

pub fn add_turn(runtime: &Runtime, id: &str, message: impl FnOnce(&Chat) -> Message) -> Uuid {
    runtime.with_chat(id, |chat| transcript::add_turn(chat, message)).unwrap()
}

pub fn add_user_turn(runtime: &Runtime, id: &str, content: &str) -> Uuid {
    runtime.with_chat(id, |chat| transcript::add_user_turn(chat, content)).unwrap()
}

pub fn add_model_turn(runtime: &Runtime, id: &str, content: &str) -> Uuid {
    runtime.with_chat(id, |chat| transcript::add_model_turn(chat, content)).unwrap()
}

pub fn populate(runtime: &Runtime, id: &str, populate: impl FnOnce(&mut Chat)) {
    runtime.with_chat(id, populate).unwrap();
}

pub fn wait_refreshed(events: &Receiver<StreamEvent>, id: &str) {
    loop {
        match events.recv_timeout(Duration::from_secs(10)) {
            Ok(StreamEvent::Refreshed { chat_id }) if chat_id == id => return,
            Ok(_) => {}
            Err(error) => panic!("no refresh of chat {id}: {error}"),
        }
    }
}

pub fn awaited(events: &Receiver<StreamEvent>, done: impl Fn(&StreamEvent) -> bool) -> StreamEvent {
    loop {
        let event = events.recv_timeout(Duration::from_secs(10)).expect("the event arrives");
        if done(&event) {
            return event;
        }
    }
}

pub fn wait_for(mut done: impl FnMut() -> bool, why: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{why}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

pub fn sql(path: &Path, statement: &str, params: impl rusqlite::Params) {
    rusqlite::Connection::open(path).unwrap().execute(statement, params).unwrap();
}

pub fn closed(runtime: &Runtime, id: &str) -> PathBuf {
    runtime.close_chat(id).unwrap();
    assert!(runtime.flush().is_empty());
    runtime.catalog_entry(id).unwrap().path
}
