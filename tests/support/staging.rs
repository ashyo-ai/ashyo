
#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ashyo::chat::{Chat, Message, SettingsPatch};
use ashyo::config::{Config, Kind, ProviderKey};
use ashyo::runtime::{Runtime, StreamEvent};
use serde_json::{Value, json};

use crate::json::map;
use crate::transcript;

pub const LLAMA: &str = "meta-llama/llama-3.1-8b-instruct";

pub const KOBOLDCPP_ERROR_BODY: &str =
    r#"{"detail":{"msg":"Model failed to load.","type":"service_unavailable"}}"#;

/// The OpenRouter fixture `name`.
pub fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/openrouter")
        .join(name);
    fs::read_to_string(path).unwrap()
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
    runtime
        .save_library_object(Kind::InstructTemplate, Some(name), name, &instruct)
        .unwrap();
}

/// The config of `runtime` with OpenRouter reached over plain HTTP on the loopback `port`.
pub fn loopback_openrouter_config(runtime: &Runtime, port: u16) -> Config {
    let mut config = runtime.config();
    let provider = config
        .providers
        .iter_mut()
        .find(|provider| provider.key == ProviderKey::Openrouter)
        .unwrap();
    provider.address = "127.0.0.1".to_owned();
    provider.port = Some(port.into());
    provider.ssl = false;
    config
}

/// Override the connection of the open chat with `id` by `values`.
pub fn set_connection(runtime: &Runtime, id: &str, values: Value) {
    let patch = SettingsPatch {
        connection_overrides: map(values),
        ..Default::default()
    };
    runtime.update_chat_settings(id, &patch).unwrap();
}

/// Add a turn of the one message `message` makes to the open chat with `id`; the message's id.
pub fn add_turn(runtime: &Runtime, id: &str, message: impl FnOnce(&Chat) -> Message) -> String {
    runtime
        .with_chat(id, |chat| transcript::add_turn(chat, message))
        .unwrap()
}

/// Add a turn of one user message holding `content` to the open chat with `id`; the message's
/// id.
pub fn add_user_turn(runtime: &Runtime, id: &str, content: &str) -> String {
    runtime
        .with_chat(id, |chat| transcript::add_user_turn(chat, content))
        .unwrap()
}

/// Add a turn of one model message holding `content` to the open chat with `id`; the message's
/// id.
pub fn add_model_turn(runtime: &Runtime, id: &str, content: &str) -> String {
    runtime
        .with_chat(id, |chat| transcript::add_model_turn(chat, content))
        .unwrap()
}

/// Build in the open chat with `id` the transcript `populate` builds in a chat.
pub fn populate(runtime: &Runtime, id: &str, populate: impl FnOnce(&mut Chat)) {
    runtime.with_chat(id, populate).unwrap();
}

/// Wait for the refresh of the connection metadata of the chat with `id` started off the caller's
/// thread to be applied.
pub fn wait_refreshed(events: &Receiver<StreamEvent>, id: &str) {
    loop {
        match events.recv_timeout(Duration::from_secs(10)) {
            Ok(StreamEvent::Refreshed { chat_id }) if chat_id == id => return,
            Ok(_) => {}
            Err(error) => panic!("no refresh of chat {id}: {error}"),
        }
    }
}
