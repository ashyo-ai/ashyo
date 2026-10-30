use serde_json::{Map, Value, json};

use super::{
    Adapter, Model, ModelProvider, Price, ProviderKey, Wire, chat_messages, endpoint, maybe_parse, non_empty,
    parse_answer, place_samplers, rows, value,
};
use crate::chat::{Chat, Result};
use crate::config::{Config, EndpointIntent, Kind, Protocol, Provider, ProviderCategory};
use crate::context::Snapshot;
use crate::transport::Error;

pub const KEY: ProviderKey = ProviderKey { name: "openrouter", label: "OpenRouter" };

const PSEUDO_MODELS: &[&str] = &["openrouter/auto", "openrouter/free"];

pub const MODEL_QUANTIZATIONS: &[&str] =
    &["int4", "int8", "fp4", "mxfp4", "nvfp4", "fp6", "fp8", "mxfp8", "fp16", "bf16", "fp32", "unknown"];

const FIELDS: &[&str] = &["model", "model_providers", "model_quantizations", "allow_fallback_providers"];

const WIRE: Wire = Wire { renamed: &[("reasoning_effort", "reasoning.effort")], skipped: &[] };

pub struct Openrouter;

fn unresolvable_alias(id: &str, slug: Option<&str>) -> bool {
    id.starts_with('~') && slug.is_none_or(|slug| slug.is_empty() || slug == id)
}

impl Adapter for Openrouter {
    fn key(&self) -> ProviderKey {
        KEY
    }

    fn shipped(&self) -> Provider {
        use EndpointIntent::{ChatCompletions, ModelList, ModelProviderList};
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

    fn field_options(&self, field: &str) -> Option<&'static [&'static str]> {
        (field == "model_quantizations").then_some(MODEL_QUANTIZATIONS)
    }

    fn wire(&self, protocol: Protocol) -> Option<Wire> {
        (protocol == Protocol::ChatCompletions).then_some(WIRE)
    }

    fn encode_request(&self, snapshot: &Snapshot) -> String {
        let inputs = &snapshot.inputs;
        let mut body = Map::new();
        body.insert("stream".to_owned(), Value::Bool(true));
        body.insert("model".to_owned(), json!(inputs.model));
        place_samplers(&mut body, inputs);
        if let Some(reasoning) = body.get_mut("reasoning")
            && reasoning["effort"] == "none"
        {
            *reasoning = json!({"enabled": false});
        }
        if !inputs.routing.is_empty() {
            body.insert("provider".to_owned(), Value::Object(inputs.routing.clone()));
        }
        body.insert("plugins".to_owned(), json!([{"id": "context-compression", "enabled": false}]));
        body.insert("messages".to_owned(), chat_messages(snapshot));
        Value::Object(body).to_string()
    }

    fn parse_error(&self, json: &Value) -> String {
        let error = value(json, "error");
        if let Some(Value::String(error)) = error {
            return error.clone();
        }
        let message = error.and_then(|error| non_empty(error, "message"));
        let raw = error.and_then(|error| value(error, "metadata")).and_then(|metadata| non_empty(metadata, "raw"));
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

    fn assemble_routing(&self, chat: &Chat, config: &Config) -> Result<Map<String, Value>> {
        let setting = |key| -> Result<Value> { Ok(chat.state.setting(config, Kind::Connection, key)?.value) };
        let listed = |value: &Value| value.as_array().is_some_and(|items| !items.is_empty());
        let mut routing = Map::new();
        let providers = setting("model_providers")?;
        if listed(&providers) {
            routing.insert("order".to_owned(), providers);
        }
        if setting("allow_fallback_providers")?.as_bool() != Some(true) {
            routing.insert("allow_fallbacks".to_owned(), Value::Bool(false));
        }
        let quantizations = setting("model_quantizations")?;
        if listed(&quantizations) {
            routing.insert("quantizations".to_owned(), quantizations);
        }
        Ok(routing)
    }

    fn recoverable_overflow(&self, error: &Error, snapshot: &Snapshot) -> bool {
        let refused = matches!(error, Error::RequestFailed { status: 400, .. });
        refused && snapshot.inputs.model.as_deref().is_some_and(|model| !PSEUDO_MODELS.contains(&model))
    }

    fn decode_model_list(&self, body: &str) -> Vec<Model> {
        let mut models = Vec::new();
        for item in rows(&parse_answer(body), "data") {
            let Some(id) = non_empty(item, "id") else {
                continue;
            };
            if unresolvable_alias(id, value(item, "canonical_slug").and_then(Value::as_str)) {
                continue;
            }
            let context_length = value(item, "top_provider")
                .and_then(|top| value(top, "context_length"))
                .or_else(|| value(item, "context_length"))
                .and_then(Value::as_i64);
            let price = |key| non_empty(value(item, "pricing")?, key)?.parse().ok().filter(|price: &f64| *price >= 0.0);
            models.push(Model {
                id: id.to_owned(),
                name: non_empty(item, "name").unwrap_or(id).to_owned(),
                context_length,
                price: price("prompt").zip(price("completion")).map(|(input, output)| Price { input, output }),
            });
        }
        models
    }

    fn decode_model_provider_list(&self, body: &str) -> Vec<ModelProvider> {
        rows(&parse_answer(body), "data")
            .filter_map(|item| {
                let slug = non_empty(item, "slug")?;
                Some(ModelProvider { id: slug.to_owned(), name: non_empty(item, "name").unwrap_or(slug).to_owned() })
            })
            .collect()
    }
}
