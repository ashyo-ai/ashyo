use serde_json::{Map, Value, json};

use super::{
    Adapter, CredentialState, Model, ProviderKey, Recovery, calibrated_overhead, chat_messages, count_chat_prompt,
    endpoint, finalize_from_usage, fragments::canonical_fragment, key_credential_state, names_overflow, non_empty,
    parse_answer, place_samplers, select_tokenizer_vocabulary, value,
};
use crate::chat::{ModelMessage, token_count};
use crate::config::{EndpointIntent, Protocol, Provider, ProviderCategory};
use crate::context::{Estimate, Method, Overhead, Snapshot};
use crate::runtime::{Connection, Result, Runtime, counted};
use crate::transport::{self, Error};

pub const KEY: ProviderKey = ProviderKey("openai-compatible");

const FIELDS: &[&str] = &["base_url", "model", "extra_request_fields"];

const SAMPLERS: &[(&str, &str)] = &[
    ("frequency_penalty", "frequency_penalty"),
    ("logit_bias", "logit_bias"),
    ("max_tokens", "max_tokens"),
    ("min_p", "min_p"),
    ("presence_penalty", "presence_penalty"),
    ("reasoning_effort", "reasoning_effort"),
    ("repetition_penalty", "repetition_penalty"),
    ("seed", "seed"),
    ("stop", "stop"),
    ("temperature", "temperature"),
    ("top_a", "top_a"),
    ("top_k", "top_k"),
    ("top_p", "top_p"),
    ("verbosity", "verbosity"),
];

const CONTEXT_KEYS: &[&str] = &["context_length", "max_model_len", "context_window", "max_context_length"];

const OVERFLOW_PHRASES: &[&str] = &["context length", "maximum context", "context size", "too long"];

pub struct OpenaiCompatible;

fn parse_error(json: &Value) -> String {
    let error = value(json, "error");
    (error.and_then(|error| non_empty(error, "message")))
        .or_else(|| error.and_then(Value::as_str).filter(|text| !text.is_empty()))
        .or_else(|| non_empty(json, "message"))
        .or_else(|| non_empty(json, "detail"))
        .map_or_else(|| json.to_string(), str::to_owned)
}

fn encode_chat_request(snapshot: &Snapshot) -> String {
    let inputs = &snapshot.inputs;
    let mut body = Map::new();
    body.insert("stream".to_owned(), Value::Bool(true));
    body.insert("stream_options".to_owned(), json!({"include_usage": true}));
    if let Some(model) = &inputs.model {
        body.insert("model".to_owned(), json!(model));
    }
    body.insert("messages".to_owned(), chat_messages(snapshot));
    place_samplers(&mut body, inputs);
    for (key, extra) in &inputs.extra_fields {
        if extra.is_null() {
            body.shift_remove(key);
        } else {
            body.insert(key.clone(), extra.clone());
        }
    }
    Value::Object(body).to_string()
}

fn decode_model_list(body: &str) -> Vec<Model> {
    let body = parse_answer(body);
    let rows = value(&body, "data").and_then(Value::as_array);
    (rows.into_iter().flatten())
        .filter_map(|row| {
            let id = non_empty(row, "id")?;
            let window = |key: &&str| value(row, key).and_then(Value::as_i64).filter(|length| *length > 0);
            Some(Model { id: id.to_owned(), name: id.to_owned(), context_length: CONTEXT_KEYS.iter().find_map(window) })
        })
        .collect()
}

fn served(snapshot: &Snapshot) -> [String; 1] {
    let address = snapshot.inputs.base_url.as_deref().and_then(|base| transport::address(base).ok());
    [address.map(|(host, port)| transport::label(&host, port)).unwrap_or_default()]
}

fn reply_tokens(connection: &Connection, snapshot: &Snapshot, text: &str) -> Option<u32> {
    if text.is_empty() {
        return Some(0);
    }
    let name = select_tokenizer_vocabulary(&OpenaiCompatible, connection.runtime, &snapshot.inputs)?;
    let vocabulary = counted(connection.runtime.vocabulary(name), "Counting the reply")?;
    let count = counted(vocabulary.count(text), "Counting the reply")?;
    Some(token_count(count as u64))
}

impl Adapter for OpenaiCompatible {
    fn key(&self) -> ProviderKey {
        KEY
    }

    fn label(&self) -> &'static str {
        "OpenAI-compatible"
    }

    fn shipped(&self) -> Provider {
        use EndpointIntent::*;
        Provider {
            key: KEY,
            category: ProviderCategory::Compatible,
            address: String::new(),
            port: None,
            ssl: false,
            endpoints: vec![endpoint(ChatCompletions, "chat/completions"), endpoint(ModelList, "models")],
        }
    }

    fn connection_fields(&self) -> &'static [&'static str] {
        FIELDS
    }

    fn credential_state(&self, runtime: &Runtime, account: &str) -> CredentialState {
        key_credential_state(KEY, runtime, account)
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

    fn recover(&self, _connection: &Connection, error: &Error, _snapshot: &Snapshot) -> Recovery {
        match error {
            Error::RequestFailed { body, .. } if names_overflow(body, OVERFLOW_PHRASES) => Recovery::Replan,
            _ => Recovery::No,
        }
    }

    fn takes_typed_model(&self) -> bool {
        true
    }

    fn canonicalize_model_name(&self, _runtime: &Runtime, model: &str) -> Option<&'static str> {
        canonical_fragment(&model.to_lowercase())
    }

    fn estimate_overhead(&self, runtime: &Runtime, snapshot: &Snapshot) -> Option<Vec<(Overhead, Estimate)>> {
        calibrated_overhead(runtime, snapshot, &served(snapshot))
    }

    fn decode_model_list(&self, _runtime: &Runtime, body: &str) -> Vec<Model> {
        decode_model_list(body)
    }

    fn count_prompt(&self, connection: &Connection, snapshot: &Snapshot) -> Option<(i64, Method)> {
        count_chat_prompt(connection, snapshot, &served(snapshot))
    }

    fn finalize(
        &self,
        connection: &Connection,
        message: &mut ModelMessage,
        reasoning_tokens_base: u32,
        snapshot: &Snapshot,
    ) -> Result<()> {
        let count = |text: &str| reply_tokens(connection, snapshot, text);
        if snapshot.streamed_reasoning
            && message.reasoning_tokens <= reasoning_tokens_base
            && let Some(reasoning) = count(&message.reasoning)
        {
            message.reasoning_tokens = reasoning;
        }
        let [host] = served(snapshot);
        let served = Snapshot { served_provider: Some(host), ..snapshot.clone() };
        finalize_from_usage(connection.runtime, message, reasoning_tokens_base, &served);
        if snapshot.backend_count.is_none()
            && let Some(content) = count(&message.content)
        {
            message.completion_tokens = content;
        }
        Ok(())
    }
}
