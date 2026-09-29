#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ashyo::chat::{Chat, Message};
use ashyo::config::{Config, Kind, ProviderKey};
use ashyo::provider::openrouter;
use ashyo::runtime::{Runtime, StreamEvent};
use ashyo::settings_patch;
use serde_json::{Value, json};

use crate::json::map;
use crate::transcript;

pub const LLAMA: &str = "meta-llama/llama-3.1-8b-instruct";

/// The OpenRouter account [`stage_stub_account`] adds.
pub const STUB_ACCOUNT: &str = "Stub";

/// The key [`STUB_ACCOUNT`] holds.
pub const STUB_KEY: &str = "stub-key";

/// The account of `provider` named `account` holds the API key `key`.
pub fn stage_account(runtime: &Runtime, provider: ProviderKey, account: &str, key: &str) {
    let credential = json!({"type": "api_key", "api_key": key});
    runtime.set_credential(provider, account, credential).unwrap();
}

/// OpenRouter's account [`STUB_ACCOUNT`], holding [`STUB_KEY`].
pub fn stage_stub_account(runtime: &Runtime) {
    stage_account(runtime, openrouter::KEY, STUB_ACCOUNT, STUB_KEY);
}

pub const KOBOLDCPP_ERROR_BODY: &str = r#"{"detail":{"msg":"Model failed to load.","type":"service_unavailable"}}"#;

pub fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/openrouter").join(name);
    fs::read_to_string(path).unwrap()
}

/// `tests/goldens/<name>.golden`.
pub fn golden(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/goldens").join(format!("{name}.golden"));
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The instruct baseline on the default instruct template, with `values` over it.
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

/// `values` over the default context template.
pub fn stage_context(runtime: &Runtime, values: Value) {
    runtime.save_library_object(Kind::ContextTemplate, Some("Default"), "Default", &map(values)).unwrap();
}

/// The default context template renders the context `rows`, untrimmed and without names as stop strings.
pub fn stage_rows(runtime: &Runtime, rows: Value) {
    stage_context(runtime, json!({"rows": rows, "trim_spaces": false, "names_as_stop_strings": false}));
}

/// The staged config: the instruct baseline with `values` over it, and only the system row.
pub fn stage(runtime: &Runtime, values: Value) {
    stage_instruct(runtime, values);
    stage_rows(runtime, json!([{"section": "system_prompt"}]));
}

/// A chat on `provider`, its system prompt overridden to `system_prompt` when given, and `connection`
/// overriding its connection.
pub fn open_chat(runtime: &Runtime, provider: ProviderKey, system_prompt: Option<&str>, connection: Value) -> String {
    let id = runtime.create_chat(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(provider)),
        system_prompt: system_prompt.map(|text| Some(text.to_owned())),
    );
    runtime.update_chat_settings(&id, &patch).unwrap();
    set_connection(runtime, &id, connection);
    id
}

/// The config of `runtime` with OpenRouter reached over plain HTTP on the loopback `port`.
pub fn loopback_openrouter_config(runtime: &Runtime, port: u16) -> Config {
    let mut config = runtime.config();
    let provider = config.providers.iter_mut().find(|provider| provider.key == openrouter::KEY).unwrap();
    provider.address = "127.0.0.1".to_owned();
    provider.port = Some(port.into());
    provider.ssl = false;
    config
}

pub fn set_connection(runtime: &Runtime, id: &str, values: Value) {
    let patch = settings_patch!(connection_overrides: map(values));
    runtime.update_chat_settings(id, &patch).unwrap();
}

pub fn add_turn(runtime: &Runtime, id: &str, message: impl FnOnce(&Chat) -> Message) -> String {
    runtime.with_chat(id, |chat| transcript::add_turn(chat, message)).unwrap()
}

pub fn add_user_turn(runtime: &Runtime, id: &str, content: &str) -> String {
    runtime.with_chat(id, |chat| transcript::add_user_turn(chat, content)).unwrap()
}

pub fn add_model_turn(runtime: &Runtime, id: &str, content: &str) -> String {
    runtime.with_chat(id, |chat| transcript::add_model_turn(chat, content)).unwrap()
}

pub fn populate(runtime: &Runtime, id: &str, populate: impl FnOnce(&mut Chat)) {
    runtime.with_chat(id, populate).unwrap();
}

/// Waits until the off-thread connection metadata refresh of chat `id` is applied.
pub fn wait_refreshed(events: &Receiver<StreamEvent>, id: &str) {
    loop {
        match events.recv_timeout(Duration::from_secs(10)) {
            Ok(StreamEvent::Refreshed { chat_id }) if chat_id == id => return,
            Ok(_) => {}
            Err(error) => panic!("no refresh of chat {id}: {error}"),
        }
    }
}
