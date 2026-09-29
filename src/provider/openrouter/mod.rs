//! A subscription that
//! routes among model providers and counts with a vocabulary and its reported usage.

mod models;

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::{
    Adapter, CredentialState, Model, ModelProvider, ProviderKey, Recovery, calibrated_overhead,
    count_chat_prompt, endpoint, finalize_from_usage, key_credential_state, maybe_parse, non_empty,
    parse_answer, request_samplers, value,
};
use crate::chat::{Chat, ModelMessage, Result};
use crate::config::{Config, EndpointIntent, Kind, Protocol, Provider, ProviderCategory};
use crate::context::{Estimate, Method, Overhead, Snapshot};
use crate::prompt::Inputs;
use crate::runtime::{self, Connection, Runtime, learned};
use crate::transport::Error;

pub use models::{ModelSlugs, canonicalize_model_name};

pub const KEY: ProviderKey = ProviderKey("openrouter");

/// The models that route a request to another model rather than serving it.
const PSEUDO_MODELS: &[&str] = &["openrouter/auto", "openrouter/free"];

/// The quantizations OpenRouter routes by, the options of a connection's model quantizations.
pub const MODEL_QUANTIZATIONS: &[&str] = &[
    "int4", "int8", "fp4", "mxfp4", "nvfp4", "fp6", "fp8", "mxfp8", "fp16", "bf16", "fp32",
    "unknown",
];

/// The connection-preset fields routing takes.
const FIELDS: &[&str] = &[
    "model_providers",
    "model_quantizations",
    "allow_fallback_providers",
];

/// The chat-completions samplers OpenRouter takes, each under its own sampler key.
const SAMPLERS: &[(&str, &str)] = &[
    ("frequency_penalty", "frequency_penalty"),
    ("logit_bias", "logit_bias"),
    ("max_tokens", "max_tokens"),
    ("min_p", "min_p"),
    ("presence_penalty", "presence_penalty"),
    ("repetition_penalty", "repetition_penalty"),
    ("seed", "seed"),
    ("stop", "stop"),
    ("temperature", "temperature"),
    ("top_a", "top_a"),
    ("top_k", "top_k"),
    ("top_p", "top_p"),
    ("verbosity", "verbosity"),
];

/// What the listings teach, kept for the session.
#[derive(Default)]
struct Learned {
    slugs: ModelSlugs,
}

pub struct Openrouter;

/// A string `error`; else `message` plus the `raw` metadata's error or body; else `message`.
fn parse_error(json: &Value) -> String {
    let error = value(json, "error");
    if let Some(Value::String(error)) = error {
        return error.clone();
    }
    let message = error.and_then(|error| non_empty(error, "message"));
    let raw = error
        .and_then(|error| value(error, "metadata"))
        .and_then(|metadata| non_empty(metadata, "raw"));
    let with_message = |text: &str| match message {
        Some(message) => format!("{message}\n{text}"),
        None => text.to_owned(),
    };
    match (raw, message) {
        (Some(raw), _) if raw.starts_with('{') => {
            let inner = maybe_parse(raw);
            match (message, value(&inner, "error")) {
                (Some(_), Some(Value::String(inner))) => with_message(inner),
                _ => with_message(raw),
            }
        }
        (Some(raw), _) => with_message(raw),
        (None, Some(message)) => message.to_owned(),
        (None, None) => String::new(),
    }
}

/// Streamed; routing only when there is any; context compression turned off.
fn encode_chat_request(snapshot: &Snapshot) -> String {
    let inputs = &snapshot.inputs;
    let mut body = Map::new();
    body.insert("stream".to_owned(), Value::Bool(true));
    body.insert("model".to_owned(), json!(inputs.model));
    body.extend(request_samplers(inputs));
    if !inputs.routing.is_empty() {
        let routing: Map<String, Value> = inputs.routing.iter().cloned().collect();
        body.insert("provider".to_owned(), Value::Object(routing));
    }
    body.insert(
        "plugins".to_owned(),
        json!([{"id": "context-compression", "enabled": false}]),
    );
    let messages: Vec<Value> = inputs
        .build_chat_completions_messages(&snapshot.plan.selected_items())
        .into_iter()
        .map(|message| json!({"role": message.role, "content": message.content}))
        .collect();
    body.insert("messages".to_owned(), Value::Array(messages));
    Value::Object(body).to_string()
}

/// Only its model providers if named, no fallbacks unless allowed, its quantizations if named.
fn assemble_routing(chat: &Chat, config: &Config) -> Result<Vec<(String, Value)>> {
    let setting = |key| -> Result<Value> { Ok(chat.setting(config, Kind::Connection, key)?.value) };
    let listed = |value: &Value| value.as_array().is_some_and(|items| !items.is_empty());
    let mut routing = Vec::new();
    let providers = setting("model_providers")?;
    if listed(&providers) {
        routing.push(("only".to_owned(), providers));
    }
    if setting("allow_fallback_providers")?.as_bool() != Some(true) {
        routing.push(("allow_fallbacks".to_owned(), Value::Bool(false)));
    }
    let quantizations = setting("model_quantizations")?;
    if listed(&quantizations) {
        routing.push(("quantizations".to_owned(), quantizations));
    }
    Ok(routing)
}

/// A `~`-prefixed alias whose canonical `slug` names no other model cannot be resolved.
fn unresolvable_alias(id: &str, slug: Option<&str>) -> bool {
    id.starts_with('~') && slug.is_none_or(|slug| slug.is_empty() || slug == id)
}

/// Drops models without an id and unresolvable aliases, recording canonical slugs in `slugs`.
pub fn decode_model_list(body: &str, slugs: &mut ModelSlugs) -> Vec<Model> {
    let body = parse_answer(body);
    let mut models = Vec::new();
    for item in value(&body, "data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(id) = non_empty(item, "id") else {
            continue;
        };
        let slug = value(item, "canonical_slug").and_then(Value::as_str);
        if unresolvable_alias(id, slug) {
            continue;
        }
        let context_length = value(item, "top_provider")
            .and_then(|top| value(top, "context_length"))
            .or_else(|| value(item, "context_length"))
            .and_then(Value::as_i64);
        models.push(Model {
            id: id.to_owned(),
            name: non_empty(item, "name").unwrap_or(id).to_owned(),
            context_length,
        });
        if let Some(slug) = slug {
            slugs.record(id, slug);
        }
    }
    models
}

/// The providers a provider-list answer holds, those without a slug left out.
pub fn decode_model_provider_list(body: &str) -> Vec<ModelProvider> {
    let body = parse_answer(body);
    value(&body, "data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let slug = non_empty(item, "slug")?;
            Some(ModelProvider {
                id: slug.to_owned(),
                name: non_empty(item, "name").unwrap_or(slug).to_owned(),
            })
        })
        .collect()
}

/// The names of the providers the routing is restricted to, by `names` learned from the provider
/// listing; none when it is not.
fn envelope_candidate_providers(inputs: &Inputs, names: &HashMap<String, String>) -> Vec<String> {
    let only = inputs
        .routing
        .iter()
        .find(|(key, _)| key == "only")
        .and_then(|(_, slugs)| slugs.as_array());
    only.into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|slug| names.get(slug).cloned().unwrap_or_else(|| slug.to_owned()))
        .collect()
}

/// The served providers the snapshot's routing lets answer.
fn served_providers(runtime: &Runtime, snapshot: &Snapshot) -> Vec<String> {
    runtime.providers(|state| {
        envelope_candidate_providers(&snapshot.inputs, &state.model_provider_names)
    })
}

/// A 400 overflow for a model other than a pseudo model.
fn recoverable_overflow(error: &Error, snapshot: &Snapshot) -> bool {
    let refused = matches!(error, Error::RequestFailed { status: 400, .. });
    refused
        && snapshot
            .inputs
            .model
            .as_deref()
            .is_some_and(|model| !PSEUDO_MODELS.contains(&model))
}

impl Adapter for Openrouter {
    fn key(&self) -> ProviderKey {
        KEY
    }

    fn label(&self) -> &'static str {
        "OpenRouter"
    }

    fn credential_state(&self, runtime: &Runtime, account: &str) -> CredentialState {
        key_credential_state(KEY, runtime, account)
    }

    fn shipped(&self) -> Provider {
        use EndpointIntent::*;
        Provider {
            key: KEY,
            category: ProviderCategory::Subscription,
            address: "openrouter.ai".to_owned(),
            port: None,
            ssl: true,
            endpoints: vec![
                endpoint(ChatCompletions, "api/v1/chat/completions"),
                endpoint(ModelList, "api/v1/models"),
                endpoint(ModelProviderList, "api/v1/providers"),
            ],
        }
    }

    fn connection_fields(&self) -> &'static [&'static str] {
        FIELDS
    }

    /// The `model_quantizations` option vocabulary.
    fn field_options(&self, field: &str) -> Option<&'static [&'static str]> {
        (field == "model_quantizations").then_some(MODEL_QUANTIZATIONS)
    }

    fn supported_samplers(&self, protocol: Protocol) -> &'static [(&'static str, &'static str)] {
        match protocol {
            Protocol::ChatCompletions => SAMPLERS,
            Protocol::TextCompletions => &[],
        }
    }

    fn encode_request(&self, snapshot: &Snapshot) -> String {
        encode_chat_request(snapshot)
    }

    fn parse_error(&self, json: &Value) -> String {
        parse_error(json)
    }

    fn assemble_routing(&self, chat: &Chat, config: &Config) -> Result<Vec<(String, Value)>> {
        assemble_routing(chat, config)
    }

    /// Plans again smaller after a recoverable overflow.
    fn recover(&self, _connection: &Connection, error: &Error, snapshot: &Snapshot) -> Recovery {
        match recoverable_overflow(error, snapshot) {
            true => Recovery::Replan,
            false => Recovery::No,
        }
    }

    /// Resolves an alias through the slugs the listings recorded.
    fn canonicalize_model_name(&self, runtime: &Runtime, model: &str) -> Option<&'static str> {
        runtime.provider_state(KEY, |learned: &mut Learned| {
            canonicalize_model_name(model, &learned.slugs)
        })
    }

    fn estimate_overhead(
        &self,
        runtime: &Runtime,
        snapshot: &Snapshot,
    ) -> Option<Vec<(Overhead, Estimate)>> {
        calibrated_overhead(runtime, snapshot, &served_providers(runtime, snapshot))
    }

    /// Records their canonical slugs.
    fn decode_model_list(&self, runtime: &Runtime, body: &str) -> Vec<Model> {
        runtime.provider_state(KEY, |learned: &mut Learned| {
            decode_model_list(body, &mut learned.slugs)
        })
    }

    fn decode_model_provider_list(&self, body: &str) -> Vec<ModelProvider> {
        decode_model_provider_list(body)
    }

    /// The listed size of the connection's model.
    fn max_context_size(&self, connection: &Connection) -> Option<i64> {
        let model = connection.model()?;
        let url = connection.url(EndpointIntent::ModelList).ok()??;
        let body = connection.http_get(&url, "Context window detection failed.");
        let body = learned(body, "Fetching the context size")?;
        self.decode_model_list(connection.runtime, &body)
            .into_iter()
            .find(|entry| entry.id == model)?
            .context_length
    }

    fn count_prompt(&self, connection: &Connection, snapshot: &Snapshot) -> Option<(i64, Method)> {
        let providers = served_providers(connection.runtime, snapshot);
        count_chat_prompt(connection, snapshot, &providers)
    }

    fn finalize(
        &self,
        connection: &Connection,
        message: &mut ModelMessage,
        reasoning_tokens_base: u64,
        snapshot: &Snapshot,
    ) -> runtime::Result<()> {
        finalize_from_usage(connection.runtime, message, reasoning_tokens_base, snapshot);
        Ok(())
    }
}
