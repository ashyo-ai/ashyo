use serde_json::{Value, json};

use super::openai_compatible::OpenaiCompatible;
use super::{Adapter, Model, ProviderKey, Recovery, ServerTokens, Wire, endpoint, parse_answer, value};
use crate::auth::form;
use crate::config::{EndpointIntent, Protocol, Provider, ProviderCategory};
use crate::context::Snapshot;
use crate::runtime::{Connection, Result, Runtime, learned};
use crate::transport::Error;

pub const KEY: ProviderKey = ProviderKey { name: "llamacpp", label: "llama.cpp" };

const FIELDS: &[&str] = &["address", "port", "model", "extra_request_fields"];

pub struct Llamacpp;

fn tokenize(connection: &Connection, text: &str, add_special: bool) -> Result<Option<i64>> {
    let Some(url) = connection.url(EndpointIntent::TokenCount)? else {
        return Ok(None);
    };
    let mut body = json!({"content": text, "add_special": add_special});
    if let Some(model) = connection.model() {
        body["model"] = Value::String(model);
    }
    let answer = connection.http_post(&url, &body.to_string(), "Token count failed.")?;
    let tokens = value(&parse_answer(&answer), "tokens").and_then(Value::as_array).map(Vec::len);
    Ok(tokens.and_then(|tokens| i64::try_from(tokens).ok()))
}

fn decode_context_size(body: &str) -> Option<i64> {
    let body = parse_answer(body);
    let size = |json: &Value| value(json, "n_ctx").and_then(Value::as_i64);
    value(&body, "default_generation_settings").and_then(size).or_else(|| size(&body))
}

impl Adapter for Llamacpp {
    fn key(&self) -> ProviderKey {
        KEY
    }

    fn shipped(&self) -> Provider {
        use EndpointIntent::{MaxContext, ModelList, TextCompletions, TokenCount};
        Provider {
            key: KEY,
            category: ProviderCategory::SelfHosted,
            address: "127.0.0.1".to_owned(),
            port: Some(8080),
            ssl: false,
            endpoints: vec![
                endpoint(TextCompletions, "v1/completions"),
                endpoint(ModelList, "v1/models"),
                endpoint(TokenCount, "tokenize"),
                endpoint(MaxContext, "props"),
            ],
        }
    }

    fn connection_fields(&self) -> &'static [&'static str] {
        FIELDS
    }

    fn wire(&self, protocol: Protocol) -> Option<Wire> {
        match protocol {
            Protocol::TextCompletions => OpenaiCompatible.wire(protocol),
            Protocol::ChatCompletions => None,
        }
    }

    fn encode_request(&self, snapshot: &Snapshot) -> String {
        OpenaiCompatible.encode_request(snapshot)
    }

    fn parse_error(&self, json: &Value) -> String {
        OpenaiCompatible.parse_error(json)
    }

    fn recover(&self, connection: &Connection, error: &Error, snapshot: &Snapshot) -> Recovery {
        OpenaiCompatible.recover(connection, error, snapshot)
    }

    fn offers_loaded_model(&self) -> bool {
        true
    }

    fn estimator_margin(&self, _protocol: Protocol) -> i64 {
        0
    }

    fn canonicalize_model_name(&self, runtime: &Runtime, model: &str) -> Option<&'static str> {
        OpenaiCompatible.canonicalize_model_name(runtime, model)
    }

    fn decode_model_list(&self, runtime: &Runtime, body: &str) -> Vec<Model> {
        OpenaiCompatible.decode_model_list(runtime, body)
    }

    fn provider_model(&self, connection: &Connection) -> Result<Option<String>> {
        if let Some(model) = connection.model() {
            return Ok(Some(model));
        }
        let Some(url) = connection.url(EndpointIntent::ModelList)? else {
            return Ok(None);
        };
        let body = connection.http_get(&url, "Model detection failed.")?;
        Ok(self.decode_model_list(connection.runtime, &body).into_iter().next().map(|model| model.id))
    }

    fn max_context_size(&self, connection: &Connection) -> Option<i64> {
        let url = connection.url(EndpointIntent::MaxContext).ok()??;
        let url = match connection.model() {
            Some(model) => format!("{url}?{}", form(&[("model", &model)])),
            None => url,
        };
        let body = connection.http_get(&url, "Context window detection failed.");
        decode_context_size(&learned(body, "Fetching the context size")?)
    }

    fn server_tokens(&self) -> Option<ServerTokens> {
        Some(tokenize)
    }
}
