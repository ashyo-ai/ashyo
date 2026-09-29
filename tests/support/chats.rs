//! Chats staged in memory over a config.

#![allow(dead_code)]

use ashyo::chat::Chat;
use ashyo::config::{Config, Kind, ProviderKey};
use ashyo::provider::openrouter;
use ashyo::settings_patch;
use serde_json::{Value, json};

use crate::json::map;

/// The default context template renders the context `rows`, untrimmed.
pub fn config(rows: Value) -> Config {
    let mut config = Config::default();
    stage_context(&mut config, json!({"rows": rows, "trim_spaces": false}));
    config
}

/// `values` over the default context template.
pub fn stage_context(config: &mut Config, values: Value) {
    config.update_item(Kind::ContextTemplate, "Default", &map(values)).unwrap();
}

/// `values` over the default instruct template, the instruct baseline.
pub fn stage_instruct(config: &mut Config, values: Value) {
    config.update_item(Kind::InstructTemplate, "Raw role labels", &map(values)).unwrap();
}

/// A chat on `provider`, its system prompt overridden to `system_prompt` when given.
pub fn chat(config: &mut Config, provider: ProviderKey, system_prompt: Option<&str>) -> Chat {
    let mut chat = Chat::new(None);
    let patch = settings_patch!(
        connection_provider: Some(Some(provider)),
        system_prompt: system_prompt.map(|text| Some(text.to_owned())),
    );
    chat.update_settings(config, &patch).unwrap();
    chat
}

/// On OpenRouter's `model`.
pub fn openrouter_chat(config: &mut Config, model: &str, system_prompt: Option<&str>) -> Chat {
    let mut chat = chat(config, openrouter::KEY, system_prompt);
    chat.set_setting(config, Kind::Connection, "model", &json!(model)).unwrap();
    chat
}
