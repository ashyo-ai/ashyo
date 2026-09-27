//! OpenRouter: chat completions with provider routing, its model and provider lists, its error
//! bodies, and the overflow it refuses a prompt for.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::{Map, Value, json};

use log::trace;

use super::{maybe_parse, non_empty, parse_answer, request_samplers, value};
use crate::chat::{Chat, Result};
use crate::config::{Config, Kind};
use crate::context::Snapshot;
use crate::prompt::{Inputs, Role};
use crate::tokenizer::ModelSlugs;
use crate::transport::Error;

/// The models that route a request to another model rather than serving it.
const PSEUDO_MODELS: &[&str] = &["openrouter/auto", "openrouter/free"];

/// The quantizations OpenRouter routes by, the options of a connection's model quantizations.
pub const MODEL_QUANTIZATIONS: &[&str] = &[
    "int4", "int8", "fp4", "mxfp4", "nvfp4", "fp6", "fp8", "mxfp8", "fp16", "bf16", "fp32",
    "unknown",
];

/// A model OpenRouter lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Model {
    pub id: String,
    /// Its name, else its id.
    pub name: String,
    /// The tokens its context window holds: its top provider's, else its own.
    pub context_length: Option<i64>,
}

/// A provider OpenRouter routes to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelProvider {
    /// Its slug.
    pub id: String,
    /// Its name, else its slug.
    pub name: String,
}

/// The message of an error body: a string `error` itself; else its `message` and, on the next
/// line, the `error` of its metadata's `raw` body when that is JSON with a string error, or else
/// the raw body; else its `message`; else nothing.
pub(super) fn parse_error(json: &Value) -> String {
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

/// The chat-completions request: streamed, the model, the samplers, the routing when there is
/// any, context compression turned off, then the messages.
pub(super) fn encode_chat_request(snapshot: &Snapshot) -> String {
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

/// The routing of the connection of `chat`: only its model providers, if it names any; no
/// fallbacks, unless it allows them; and its quantizations, if it names any.
pub(super) fn assemble_routing(chat: &Chat, config: &Config) -> Result<Vec<(String, Value)>> {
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

/// Whether the model `id` is an alias (`~`-prefixed) whose canonical `slug` names no other
/// model, so that it cannot be resolved.
fn unresolvable_alias(id: &str, slug: Option<&str>) -> bool {
    id.starts_with('~') && slug.is_none_or(|slug| slug.is_empty() || slug == id)
}

/// The models a model-list answer holds, those without an id and the unresolvable aliases left
/// out, recording each listed model's canonical slug in `slugs`.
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

/// The chat-completions prompt of the snapshot's selected candidates as the proxy template a
/// vocabulary counts it in: each message as a ChatML turn, then an open assistant turn.
pub fn render_proxy_prompt(snapshot: &Snapshot) -> String {
    let messages = snapshot
        .inputs
        .build_chat_completions_messages(&snapshot.plan.selected_items());
    let mut prompt = String::new();
    for message in messages {
        let role = match message.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        prompt.push_str(&format!(
            "<|im_start|>{role}\n{}<|im_end|>\n",
            message.content
        ));
    }
    prompt.push_str("<|im_start|>assistant\n");
    trace!("Rendered the proxy prompt: {prompt}");
    prompt
}

/// The providers an envelope fit for the prompt of `inputs` may come from: the names, as
/// `names` gives them for each slug, of those the routing is restricted to; none when it is not.
pub(crate) fn envelope_candidate_providers(
    inputs: &Inputs,
    names: &HashMap<String, String>,
) -> Vec<String> {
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

/// Whether `error` refuses the prompt of `snapshot` as a 400 for a model other than a pseudo
/// model.
pub(super) fn recoverable_overflow(error: &Error, snapshot: &Snapshot) -> bool {
    let refused = matches!(error, Error::RequestFailed { status: 400, .. });
    refused
        && snapshot
            .inputs
            .model
            .as_deref()
            .is_some_and(|model| !PSEUDO_MODELS.contains(&model))
}
