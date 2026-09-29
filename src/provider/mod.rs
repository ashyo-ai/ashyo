
mod koboldcpp;
mod openrouter;

use log::warn;
use serde_json::{Map, Value};

use crate::chat::{Chat, Result};
use crate::config::{Config, ProviderKey, request_sampler_value};
use crate::context::{RequestType, Snapshot};
use crate::prompt::Inputs;
use crate::transport::Error;

pub(crate) use koboldcpp::{decode_count, decode_current_model, encode_token_count};
pub(crate) use openrouter::envelope_candidate_providers;
pub use openrouter::{
    MODEL_QUANTIZATIONS, Model, ModelProvider, decode_model_list, decode_model_provider_list,
    render_proxy_prompt,
};

/// `data`'s `key`, absent when null or false.
fn value<'a>(data: &'a Value, key: &str) -> Option<&'a Value> {
    data.get(key)
        .filter(|value| !matches!(value, Value::Null | Value::Bool(false)))
}

fn non_empty<'a>(data: &'a Value, key: &str) -> Option<&'a str> {
    value(data, key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn maybe_parse(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

/// An endpoint's answer `body` parsed as JSON, or null, logged at `warn`, when it is not JSON.
fn parse_answer(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|error| {
        warn!("A backend answer is not JSON, so it taught nothing: {error}");
        Value::Null
    })
}

/// Each sampler under the provider's name for it; a real keeps its fractional part.
fn request_samplers(inputs: &Inputs) -> Map<String, Value> {
    let supported = inputs.provider.supported_samplers();
    inputs
        .samplers
        .iter()
        .map(|(name, value)| {
            let value = match supported.iter().find(|(_, taken)| taken == name) {
                Some((key, _)) => request_sampler_value(inputs.protocol, key, value),
                None => value.clone(),
            };
            (name.clone(), value)
        })
        .collect()
}

/// The last message is left open when continuing.
pub(crate) fn render_text_completions_prompt(snapshot: &Snapshot) -> String {
    let continuing = snapshot.request_type == RequestType::CompletionContinue;
    snapshot
        .inputs
        .render_text_completions_prompt(&snapshot.plan.selected_items(), continuing)
        .unwrap_or_default()
}

pub fn encode_request(snapshot: &Snapshot) -> String {
    match snapshot.inputs.provider {
        ProviderKey::Koboldcpp => koboldcpp::encode_text_request(snapshot),
        ProviderKey::Openrouter => openrouter::encode_chat_request(snapshot),
    }
}

pub fn parse_error(provider: ProviderKey) -> fn(&Value) -> String {
    match provider {
        ProviderKey::Koboldcpp => koboldcpp::parse_error,
        ProviderKey::Openrouter => openrouter::parse_error,
    }
}

/// Only OpenRouter routes.
pub(crate) fn assemble_routing(
    provider: ProviderKey,
    chat: &Chat,
    config: &Config,
) -> Result<Vec<(String, Value)>> {
    match provider {
        ProviderKey::Koboldcpp => Ok(Vec::new()),
        ProviderKey::Openrouter => openrouter::assemble_routing(chat, config),
    }
}

/// OpenRouter's 400 for self-routed models only; koboldcpp counts the exact prompt, so never.
pub fn recoverable_overflow(error: &Error, snapshot: &Snapshot) -> bool {
    match snapshot.inputs.provider {
        ProviderKey::Koboldcpp => false,
        ProviderKey::Openrouter => openrouter::recoverable_overflow(error, snapshot),
    }
}
