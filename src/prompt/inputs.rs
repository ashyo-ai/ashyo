use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{Macros, OutletFeed};
use crate::chat::{Chat, Error, Result};
use crate::config::{
    Config, ConnectionPreset, ContextRow, InstructTemplate, Kind, PromptPostProcessing, Protocol, ProviderKey,
    sampler_active,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Inputs {
    pub provider: ProviderKey,
    pub model: Option<String>,
    pub protocol: Protocol,
    pub samplers: Map<String, Value>,
    pub routing: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extra_fields: Map<String, Value>,
    pub instruct: Option<InstructTemplate>,
    pub rows: Vec<ContextRow>,
    pub example_separator: String,
    pub chat_start: String,
    pub squash_system_messages: bool,
    pub prompt_post_processing: PromptPostProcessing,
    pub persona: String,
    pub character: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefix_outlets: Vec<(usize, Vec<OutletFeed>)>,
}

fn samplers(chat: &Chat, config: &Config, provider: ProviderKey, protocol: Protocol) -> Result<Map<String, Value>> {
    let supported = provider.adapter().supported_samplers(protocol);
    let mut samplers = Map::new();
    for key in config.sampler_keys(protocol) {
        let Some(&(_, name)) = supported.iter().find(|(sampler, _)| *sampler == key) else {
            continue;
        };
        let mut value = chat.state.setting(config, Kind::samplers(protocol), &key)?.value;
        if protocol == Protocol::TextCompletions {
            match key.as_str() {
                "banned_tokens" => {
                    let mut tokens: Vec<Value> =
                        config.sampler_globals.banned_tokens.iter().map(|token| Value::from(token.as_str())).collect();
                    tokens.extend(value.as_array().into_iter().flatten().cloned());
                    value = Value::Array(tokens);
                }
                "stop" => value = Value::from(chat.text_completions_stop_sequences(config)?),
                _ => {}
            }
        }
        if sampler_active(&key, &value) {
            samplers.insert(name.to_owned(), value);
        }
    }
    Ok(samplers)
}

fn connection_value(chat: &Chat, config: &Config, provider: ProviderKey, key: &str) -> Result<Value> {
    match ConnectionPreset::persists(key, config.provider(provider)) {
        true => Ok(chat.state.setting(config, Kind::Connection, key)?.value),
        false => Ok(Value::Null),
    }
}

impl Inputs {
    pub fn freeze(chat: &Chat, config: &Config) -> Result<Inputs> {
        let provider = chat.state.provider(config).ok_or(Error::NoProvider)?;
        let protocol = chat.state.protocol(config).ok_or(Error::NoProvider)?;
        let text = protocol == Protocol::TextCompletions;
        let context = chat.state.context_template(config)?;
        let instruct = if text { Some(chat.state.instruct_template(config)?) } else { None };
        let model = chat.state.setting(config, Kind::Connection, "model")?.value;
        let base_url = connection_value(chat, config, provider, "base_url")?;
        let extra_fields = connection_value(chat, config, provider, "extra_request_fields")?;
        Ok(Inputs {
            provider,
            model: model.as_str().map(str::to_owned),
            protocol,
            samplers: samplers(chat, config, provider, protocol)?,
            routing: provider.adapter().assemble_routing(chat, config)?,
            base_url: base_url.as_str().map(str::to_owned),
            extra_fields: extra_fields.as_object().cloned().unwrap_or_default(),
            instruct: instruct.cloned(),
            rows: context.rows.clone(),
            example_separator: context.example_separator.clone(),
            chat_start: context.chat_start.clone(),
            squash_system_messages: context.squash_system_messages,
            prompt_post_processing: if text { PromptPostProcessing::None } else { context.prompt_post_processing },
            persona: chat.state.speaker(config, Kind::Persona),
            character: chat.state.speaker(config, Kind::Character),
            prefix_outlets: Vec::new(),
        })
    }

    pub(crate) fn expand_row_prefixes(&mut self, macros: &Macros) {
        for row in &mut self.rows {
            row.prefix = macros.expand(&row.prefix);
        }
    }
}
