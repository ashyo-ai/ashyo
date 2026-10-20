#![allow(dead_code)]

use ashyo::chat::{Chat, Patch};
use ashyo::config::{Config, Kind, ProviderKey};
use ashyo::provider::openrouter;
use ashyo::settings_patch;
use serde_json::{Value, json};

use super::json::map;

pub fn config(rows: &Value) -> Config {
    let mut config = Config::default();
    stage_context(&mut config, json!({"rows": rows, "trim_spaces": false}));
    config
}

pub fn stage_context(config: &mut Config, values: Value) {
    config.update_item(Kind::ContextTemplate, "Default", &map(values)).unwrap();
}

pub fn stage_instruct(config: &mut Config, values: Value) {
    config.update_item(Kind::InstructTemplate, "Raw role labels", &map(values)).unwrap();
}

pub fn chat(config: &mut Config, provider: ProviderKey, system_prompt: Option<&str>) -> Chat {
    let mut chat = Chat::new(None);
    let patch = settings_patch!(
        connection_provider: Patch::Set(provider),
        system_prompt: system_prompt.map_or(Patch::Keep, |text| Patch::Set(text.to_owned())),
    );
    chat.update_settings(config, &patch).unwrap();
    chat
}

pub fn openrouter_chat(config: &mut Config, model: &str, system_prompt: Option<&str>) -> Chat {
    let mut chat = chat(config, openrouter::KEY, system_prompt);
    chat.set_setting(config, Kind::Connection, "model", &json!(model)).unwrap();
    chat
}
