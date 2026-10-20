mod models;

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::{
    Adapter, Model, ModelProvider, ProviderKey, Recovery, Wire, calibrated_overhead, chat_messages, count_chat_prompt,
    endpoint, maybe_parse, non_empty, parse_answer, place_samplers, rows, value,
};
use crate::chat::{Chat, Result};
use crate::config::{Config, EndpointIntent, Kind, Protocol, Provider, ProviderCategory};
use crate::context::{Estimate, Method, Overhead, Snapshot};
use crate::prompt::Inputs;
use crate::runtime::{Connection, Runtime};
use crate::transport::Error;

pub use models::{ModelSlugs, canonicalize_model_name};

pub const KEY: ProviderKey = ProviderKey { name: "openrouter", label: "OpenRouter" };

const PSEUDO_MODELS: &[&str] = &["openrouter/auto", "openrouter/free"];

pub const MODEL_QUANTIZATIONS: &[&str] =
    &["int4", "int8", "fp4", "mxfp4", "nvfp4", "fp6", "fp8", "mxfp8", "fp16", "bf16", "fp32", "unknown"];

const FIELDS: &[&str] = &["model", "model_providers", "model_quantizations", "allow_fallback_providers"];

const WIRE: Wire = Wire { renamed: &[("reasoning_effort", "reasoning.effort")], skipped: &[] };

#[derive(Default)]
struct Learned {
    slugs: ModelSlugs,
}

pub struct Openrouter;

fn unresolvable_alias(id: &str, slug: Option<&str>) -> bool {
    id.starts_with('~') && slug.is_none_or(|slug| slug.is_empty() || slug == id)
}

pub fn decode_model_list(body: &str, slugs: &mut ModelSlugs) -> Vec<Model> {
    let mut models = Vec::new();
    for item in rows(&parse_answer(body), "data") {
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

fn envelope_candidate_providers(inputs: &Inputs, names: &HashMap<String, String>) -> Vec<String> {
    let only = inputs.routing.get("only").and_then(Value::as_array);
    only.into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|slug| names.get(slug).cloned().unwrap_or_else(|| slug.to_owned()))
        .collect()
}

fn served_providers(runtime: &Runtime, snapshot: &Snapshot) -> Vec<String> {
    runtime.providers(|state| envelope_candidate_providers(&snapshot.inputs, &state.model_provider_names))
}

fn recoverable_overflow(error: &Error, snapshot: &Snapshot) -> bool {
    let refused = matches!(error, Error::RequestFailed { status: 400, .. });
    refused && snapshot.inputs.model.as_deref().is_some_and(|model| !PSEUDO_MODELS.contains(&model))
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
            routing.insert("only".to_owned(), providers);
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

    fn recover(&self, _connection: &Connection, error: &Error, snapshot: &Snapshot) -> Recovery {
        if recoverable_overflow(error, snapshot) { Recovery::Replan } else { Recovery::No }
    }

    fn canonicalize_model_name(&self, runtime: &Runtime, model: &str) -> Option<&'static str> {
        runtime.provider_state(KEY, |learned: &mut Learned| canonicalize_model_name(model, &learned.slugs))
    }

    fn estimate_overhead(&self, runtime: &Runtime, snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        calibrated_overhead(runtime, snapshot, &served_providers(runtime, snapshot))
    }

    fn decode_model_list(&self, runtime: &Runtime, body: &str) -> Vec<Model> {
        runtime.provider_state(KEY, |learned: &mut Learned| decode_model_list(body, &mut learned.slugs))
    }

    fn decode_model_provider_list(&self, body: &str) -> Vec<ModelProvider> {
        rows(&parse_answer(body), "data")
            .filter_map(|item| {
                let slug = non_empty(item, "slug")?;
                Some(ModelProvider { id: slug.to_owned(), name: non_empty(item, "name").unwrap_or(slug).to_owned() })
            })
            .collect()
    }

    fn count_prompt(&self, connection: &Connection, snapshot: &Snapshot) -> Option<(i64, Method)> {
        let providers = served_providers(connection.runtime, snapshot);
        count_chat_prompt(connection, snapshot, &providers)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::chat::Patch;
    use crate::settings_patch;
    use crate::support::json::map;

    #[test]
    fn a_pinned_slug_names_its_envelope_by_its_learned_provider_name_or_else_by_itself() {
        let mut config = Config::default();
        let mut chat = Chat::new(None);
        let patch = settings_patch!(
            connection_provider: Patch::Set(KEY),
            connection_overrides: map(json!({"model_providers": ["alpha", "beta"]})),
        );
        chat.update_settings(&mut config, &patch).unwrap();
        let inputs = Inputs::freeze(&chat, &config).unwrap();
        let names = HashMap::from([("alpha".to_owned(), "Alpha".to_owned())]);
        assert_eq!(envelope_candidate_providers(&inputs, &names), ["Alpha", "beta"]);
    }
}
