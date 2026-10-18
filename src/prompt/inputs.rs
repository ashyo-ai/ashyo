use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Macros, OutletFeed};
use crate::chat::{Chat, Error, Result};
use crate::config::{
    Config, ConnectionPreset, ContextRow, IncludeNames, InstructTemplate, Kind, PromptPostProcessing, Protocol,
    ProviderKey, sampler_active,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstructValues {
    pub include_names: IncludeNames,
    pub system_uses_user_format: bool,
    pub wrap_sequences_with_newlines: bool,
    pub user_prefix: String,
    pub user_suffix: String,
    pub user_filler_message: String,
    pub assistant_prefix: String,
    pub assistant_suffix: String,
    pub turn_end_assistant_prefix: String,
    pub system_prefix: String,
    pub system_suffix: String,
    pub story_string_prefix: String,
    pub story_string_suffix: String,
    pub reasoning_prefix: String,
    pub reasoning_suffix: String,
    pub generation_emits_empty_reasoning: bool,
}

impl From<&InstructTemplate> for InstructValues {
    fn from(template: &InstructTemplate) -> Self {
        InstructValues {
            include_names: template.include_names,
            system_uses_user_format: template.system_uses_user_format,
            wrap_sequences_with_newlines: template.wrap_sequences_with_newlines,
            user_prefix: template.user_prefix.clone(),
            user_suffix: template.user_suffix.clone(),
            user_filler_message: template.user_filler_message.clone(),
            assistant_prefix: template.assistant_prefix.clone(),
            assistant_suffix: template.assistant_suffix.clone(),
            turn_end_assistant_prefix: template.turn_end_assistant_prefix.clone(),
            system_prefix: template.system_prefix.clone(),
            system_suffix: template.system_suffix.clone(),
            story_string_prefix: template.story_string_prefix.clone(),
            story_string_suffix: template.story_string_suffix.clone(),
            reasoning_prefix: template.reasoning_prefix.clone(),
            reasoning_suffix: template.reasoning_suffix.clone(),
            generation_emits_empty_reasoning: template.generation_emits_empty_reasoning,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Inputs {
    pub provider: ProviderKey,
    pub model: Option<String>,
    pub protocol: Protocol,
    pub samplers: Vec<(String, Value)>,
    pub routing: Vec<(String, Value)>,
    pub base_url: Option<String>,
    pub extra_fields: Vec<(String, Value)>,
    pub instruct_template: Option<String>,
    pub instruct: Option<InstructValues>,
    pub rows: Vec<ContextRow>,
    pub example_separator: String,
    pub chat_start: String,
    pub squash_system_messages: bool,
    pub prompt_post_processing: PromptPostProcessing,
    pub persona: String,
    pub character: String,
    pub prefix_outlets: Vec<(usize, Vec<OutletFeed>)>,
}

fn samplers(chat: &Chat, config: &Config, provider: ProviderKey, protocol: Protocol) -> Result<Vec<(String, Value)>> {
    let supported = provider.adapter().supported_samplers(protocol);
    let mut samplers = Vec::new();
    for key in config.sampler_keys(protocol) {
        let Some(&(_, name)) = supported.iter().find(|(sampler, _)| *sampler == key) else {
            continue;
        };
        let mut value = chat.setting(config, Kind::samplers(protocol), &key)?.value;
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
            samplers.push((name.to_owned(), value));
        }
    }
    Ok(samplers)
}

fn connection_value(chat: &Chat, config: &Config, provider: ProviderKey, key: &str) -> Result<Value> {
    match ConnectionPreset::persists(key, config.provider(provider)) {
        true => Ok(chat.setting(config, Kind::Connection, key)?.value),
        false => Ok(Value::Null),
    }
}

impl Inputs {
    pub fn freeze(chat: &Chat, config: &Config) -> Result<Inputs> {
        let provider = chat.provider(config).ok_or(Error::NoProvider)?;
        let protocol = chat.protocol(config).ok_or(Error::NoProvider)?;
        let text = protocol == Protocol::TextCompletions;
        let context = chat.context_template(config)?;
        let instruct = if text { Some(chat.instruct_template(config)?) } else { None };
        let model = chat.setting(config, Kind::Connection, "model")?.value;
        let base_url = connection_value(chat, config, provider, "base_url")?;
        let extra_fields = connection_value(chat, config, provider, "extra_request_fields")?;
        Ok(Inputs {
            provider,
            model: model.as_str().map(str::to_owned),
            protocol,
            samplers: samplers(chat, config, provider, protocol)?,
            routing: provider.adapter().assemble_routing(chat, config)?,
            base_url: base_url.as_str().map(str::to_owned),
            extra_fields: (extra_fields.as_object().into_iter().flatten())
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            instruct_template: instruct.map(|template| template.name.clone()),
            instruct: instruct.map(Into::into),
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
